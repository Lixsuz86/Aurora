//! MIR optimisation passes.
//!
//! The lowering pipeline produces a slot-based MIR where every source binding
//! and temporary lives in a local slot. The passes here keep that model
//! semantics-preserving while reducing the number of loads and stores:
//!
//! - [`mem2reg_function`] promotes whole-local variables that are never
//!   projected or address-taken into SSA-style temporaries with explicit
//!   `Phi` instructions at control-flow merges.
//! - [`simplify_function`] performs block-local copy propagation and removes
//!   side-effect-free assignments whose destination is never read again.
//! - [`optimize_function`] / [`optimize_module`] run both in order.

use crate::mir::{
    BlockId, Callee, Function, LocalDecl, LocalId, Module, Operand, Place, Projection, Rvalue,
    Statement, Terminator,
};
use crate::types::MirType;
use std::collections::{HashMap, HashSet};

/// Runs the default MIR optimisation pipeline (`mem2reg` + simplification)
/// over every function in `module`.
pub fn optimize_module(module: &mut Module) {
    for function in &mut module.functions {
        optimize_function(function);
    }
}

/// Runs `mem2reg` followed by simplification on a single function.
pub fn optimize_function(function: &mut Function) {
    mem2reg_function(function);
    simplify_function(function);
}

/// Runs `mem2reg` over every function in `module`.
pub fn mem2reg(module: &mut Module) {
    for function in &mut module.functions {
        mem2reg_function(function);
    }
}

/// Runs simplification over every function in `module`.
pub fn simplify_module(module: &mut Module) {
    for function in &mut module.functions {
        simplify_function(function);
    }
}

// ---------------------------------------------------------------------------
// CFG helpers
// ---------------------------------------------------------------------------

fn successors(terminator: Option<&Terminator>) -> Vec<BlockId> {
    match terminator {
        Some(Terminator::Goto(target)) => vec![*target],
        Some(Terminator::If {
            then_block,
            else_block,
            ..
        }) => {
            let mut result = vec![*then_block];
            if else_block != then_block {
                result.push(*else_block);
            }
            result
        }
        Some(Terminator::SwitchInt {
            targets, otherwise, ..
        }) => {
            let mut result = Vec::new();
            for (_, target) in targets {
                if !result.contains(target) {
                    result.push(*target);
                }
            }
            if !result.contains(otherwise) {
                result.push(*otherwise);
            }
            result
        }
        Some(Terminator::Return(_) | Terminator::Unreachable) | None => Vec::new(),
    }
}

fn predecessors(function: &Function) -> Vec<Vec<BlockId>> {
    let mut preds = vec![Vec::new(); function.blocks.len()];
    for (block, item) in function.blocks.iter().enumerate() {
        for target in successors(item.terminator.as_ref()) {
            if let Some(list) = preds.get_mut(target) {
                if !list.contains(&block) {
                    list.push(block);
                }
            }
        }
    }
    preds
}

fn reachable_blocks(function: &Function) -> Vec<bool> {
    let mut reachable = vec![false; function.blocks.len()];
    let mut stack = vec![function.entry];
    while let Some(block) = stack.pop() {
        let Some(item) = reachable.get_mut(block) else {
            continue;
        };
        if *item {
            continue;
        }
        *item = true;
        if let Some(block) = function.blocks.get(block) {
            for target in successors(block.terminator.as_ref()) {
                stack.push(target);
            }
        }
    }
    reachable
}

struct Dominance {
    children: Vec<Vec<BlockId>>,
    frontier: Vec<HashSet<BlockId>>,
}

fn compute_dominance(function: &Function) -> Dominance {
    let count = function.blocks.len();
    let preds = predecessors(function);
    let reachable = reachable_blocks(function);
    let all: HashSet<BlockId> = (0..count).filter(|block| reachable[*block]).collect();

    let mut dom: Vec<HashSet<BlockId>> = vec![HashSet::new(); count];
    for block in 0..count {
        if !reachable[block] {
            continue;
        }
        if block == function.entry {
            dom[block].insert(block);
        } else {
            dom[block].clone_from(&all);
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for block in 0..count {
            if !reachable[block] || block == function.entry {
                continue;
            }
            let mut intersection: Option<HashSet<BlockId>> = None;
            for pred in &preds[block] {
                if !reachable[*pred] {
                    continue;
                }
                intersection = Some(match intersection {
                    None => dom[*pred].clone(),
                    Some(current) => current.intersection(&dom[*pred]).copied().collect(),
                });
            }
            let mut next = intersection.unwrap_or_default();
            next.insert(block);
            if next != dom[block] {
                dom[block] = next;
                changed = true;
            }
        }
    }

    let mut idom = vec![None; count];
    for block in 0..count {
        if !reachable[block] || block == function.entry {
            continue;
        }
        idom[block] = dom[block]
            .iter()
            .copied()
            .filter(|candidate| *candidate != block)
            .max_by_key(|candidate| dom[*candidate].len());
    }

    let mut children = vec![Vec::new(); count];
    for (block, parent) in idom.iter().enumerate() {
        if let Some(parent) = parent {
            children[*parent].push(block);
        }
    }

    let mut frontier = vec![HashSet::new(); count];
    for block in 0..count {
        if !reachable[block] || preds[block].len() < 2 {
            continue;
        }
        for pred in &preds[block] {
            if !reachable[*pred] {
                continue;
            }
            let mut runner = Some(*pred);
            while let Some(current) = runner {
                if Some(current) == idom[block] {
                    break;
                }
                frontier[current].insert(block);
                runner = idom[current];
            }
        }
    }

    Dominance { children, frontier }
}

// ---------------------------------------------------------------------------
// Place / operand visitors
// ---------------------------------------------------------------------------

fn whole_local(place: &Place) -> Option<LocalId> {
    place.projections.is_empty().then_some(place.local)
}

fn is_candidate_type(ty: &MirType) -> bool {
    !matches!(ty, MirType::Unit | MirType::Never | MirType::Unknown)
}

/// Visits `place` and every place used as a dynamic index inside it.
///
/// `disqualify_base` is true only for the outer place when its address is
/// taken; index operands are reads, never address-taken themselves.
fn visit_place_with(
    place: &Place,
    disqualify_base: bool,
    on_place: &mut (impl FnMut(&Place, bool) + ?Sized),
) {
    on_place(place, disqualify_base);
    visit_place_projection_operands(place, on_place);
}

/// Visits only the index operands nested in `place`'s projections.
fn visit_place_projection_operands(
    place: &Place,
    on_place: &mut (impl FnMut(&Place, bool) + ?Sized),
) {
    for projection in &place.projections {
        if let Projection::Index(Operand::Copy(index_place)) = projection {
            visit_place_with(index_place, false, on_place);
        }
    }
}

fn visit_operand_place(operand: &Operand, on_place: &mut (impl FnMut(&Place, bool) + ?Sized)) {
    if let Operand::Copy(place) = operand {
        visit_place_with(place, false, on_place);
    }
}

fn visit_rvalue_places(value: &Rvalue, mut on_place: impl FnMut(&Place, bool)) {
    match value {
        Rvalue::Use(item)
        | Rvalue::Unary { operand: item, .. }
        | Rvalue::Cast { operand: item, .. }
        | Rvalue::WrapProtocol { operand: item, .. }
        | Rvalue::ProtocolTag(item)
        | Rvalue::UnwrapProtocol { operand: item, .. } => {
            visit_operand_place(item, &mut on_place);
        }
        Rvalue::Binary { left, right, .. } => {
            visit_operand_place(left, &mut on_place);
            visit_operand_place(right, &mut on_place);
        }
        Rvalue::Call { callee, args } => {
            match callee {
                Callee::Function(_) | Callee::Intrinsic(_) => {}
                Callee::Method { receiver, .. } => visit_operand_place(receiver, &mut on_place),
                Callee::Indirect(item) => visit_operand_place(item, &mut on_place),
            }
            for arg in args {
                visit_operand_place(arg, &mut on_place);
            }
        }
        Rvalue::AddressOf { place, .. } => visit_place_with(place, true, &mut on_place),
        Rvalue::Aggregate { fields, .. } => {
            for field in fields {
                visit_operand_place(field, &mut on_place);
            }
        }
        Rvalue::Discriminant(place) => visit_place_with(place, false, &mut on_place),
        Rvalue::Closure { captures, .. } => {
            for (_, capture) in captures {
                visit_operand_place(capture, &mut on_place);
            }
        }
        Rvalue::Phi(edges) => {
            for (_, edge) in edges {
                visit_operand_place(edge, &mut on_place);
            }
        }
        Rvalue::SizeOf(_) | Rvalue::AlignOf(_) => {}
    }
}

fn visit_terminator_operands(
    terminator: Option<&Terminator>,
    mut on_operand: impl FnMut(&Operand),
) {
    match terminator {
        Some(Terminator::If { cond, .. }) => on_operand(cond),
        Some(Terminator::SwitchInt { discr, .. }) => on_operand(discr),
        Some(Terminator::Return(Some(value))) => on_operand(value),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// mem2reg
// ---------------------------------------------------------------------------

struct Candidate {
    ty: MirType,
    def_blocks: HashSet<BlockId>,
}

struct RenameState<'a> {
    candidates: &'a HashMap<LocalId, Candidate>,
    dominance: &'a Dominance,
    phi_results: &'a HashMap<(BlockId, LocalId), LocalId>,
    stacks: &'a mut HashMap<LocalId, Vec<Operand>>,
    phi_incoming: &'a mut HashMap<(BlockId, LocalId), Vec<(BlockId, Operand)>>,
    new_locals: &'a mut Vec<LocalDecl>,
    original_locals: usize,
    def_counter: usize,
    block_count: usize,
}

impl RenameState<'_> {
    fn rewrite_place_projections(&mut self, place: &mut Place) {
        for projection in &mut place.projections {
            if let Projection::Index(operand) = projection {
                self.rewrite_operand(operand);
            }
        }
    }

    fn rewrite_operand(&mut self, operand: &mut Operand) {
        if let Operand::Copy(place) = operand {
            if let Some(local) = whole_local(place) {
                if let Some(value) = self
                    .stacks
                    .get(&local)
                    .and_then(|stack| stack.last())
                    .cloned()
                {
                    *operand = value;
                }
            } else {
                self.rewrite_place_projections(place);
            }
        }
    }

    fn current_place(&self, place: &Place) -> Place {
        if let Some(local) = whole_local(place) {
            if self.candidates.contains_key(&local) {
                if let Some(Operand::Copy(current)) =
                    self.stacks.get(&local).and_then(|stack| stack.last())
                {
                    return current.clone();
                }
            }
        }
        place.clone()
    }

    fn rewrite_rvalue(&mut self, value: &mut Rvalue) {
        match value {
            Rvalue::Use(item)
            | Rvalue::Unary { operand: item, .. }
            | Rvalue::Cast { operand: item, .. }
            | Rvalue::WrapProtocol { operand: item, .. }
            | Rvalue::ProtocolTag(item)
            | Rvalue::UnwrapProtocol { operand: item, .. } => self.rewrite_operand(item),
            Rvalue::Binary { left, right, .. } => {
                self.rewrite_operand(left);
                self.rewrite_operand(right);
            }
            Rvalue::Call { callee, args } => {
                match callee {
                    Callee::Function(_) | Callee::Intrinsic(_) => {}
                    Callee::Method { receiver, .. } => self.rewrite_operand(receiver),
                    Callee::Indirect(item) => self.rewrite_operand(item),
                }
                for arg in args {
                    self.rewrite_operand(arg);
                }
            }
            Rvalue::Aggregate { fields, .. } => {
                for field in fields {
                    self.rewrite_operand(field);
                }
            }
            Rvalue::Discriminant(place) => {
                let current = self.current_place(place);
                *place = current;
                self.rewrite_place_projections(place);
            }
            Rvalue::Closure { captures, .. } => {
                for (_, capture) in captures {
                    self.rewrite_operand(capture);
                }
            }
            Rvalue::Phi(edges) => {
                for (_, edge) in edges {
                    self.rewrite_operand(edge);
                }
            }
            Rvalue::AddressOf { place, .. } => {
                self.rewrite_place_projections(place);
            }
            Rvalue::SizeOf(_) | Rvalue::AlignOf(_) => {}
        }
    }

    fn rename_block(&mut self, block: BlockId, blocks: &mut Vec<crate::mir::BasicBlock>) {
        let mut pushed: Vec<LocalId> = Vec::new();

        // Push phi results for this block.
        let mut phi_locals: Vec<LocalId> = self
            .candidates
            .keys()
            .copied()
            .filter(|local| self.phi_results.contains_key(&(block, *local)))
            .collect();
        phi_locals.sort_unstable();
        for local in phi_locals {
            if let Some(result) = self.phi_results.get(&(block, local)).copied() {
                if let Some(stack) = self.stacks.get_mut(&local) {
                    stack.push(Operand::local(result));
                    pushed.push(local);
                }
            }
        }

        let statements = std::mem::take(&mut blocks[block].statements);
        let mut rewritten_statements = Vec::with_capacity(statements.len());
        for mut statement in statements {
            if let Statement::Assign { place, value, .. } = &mut statement {
                self.rewrite_place_projections(place);
                self.rewrite_rvalue(value);
                if let Some(local) = whole_local(place) {
                    let ty = self
                        .candidates
                        .get(&local)
                        .map(|candidate| candidate.ty.clone());
                    if let Some(ty) = ty {
                        let id = self.original_locals + self.new_locals.len();
                        self.def_counter += 1;
                        let counter = self.def_counter;
                        self.new_locals.push(LocalDecl {
                            name: format!("__ssa.{local}.{counter}"),
                            ty,
                            mutable: false,
                            is_param: false,
                        });
                        *place = Place::local(id);
                        if let Some(stack) = self.stacks.get_mut(&local) {
                            stack.push(Operand::local(id));
                            pushed.push(local);
                        }
                    }
                }
            }
            rewritten_statements.push(statement);
        }
        blocks[block].statements = rewritten_statements;

        // Rewrite terminator operand reads.
        match &mut blocks[block].terminator {
            Some(Terminator::If { cond, .. }) => {
                self.rewrite_operand(cond);
            }
            Some(Terminator::SwitchInt { discr, .. }) => {
                self.rewrite_operand(discr);
            }
            Some(Terminator::Return(Some(value))) => {
                self.rewrite_operand(value);
            }
            _ => {}
        }

        // Record incoming values for successor phis using the state at the end
        // of this block.
        let succ_targets = successors(blocks[block].terminator.as_ref());
        for succ in succ_targets {
            if succ >= self.block_count {
                continue;
            }
            let mut phi_locals: Vec<LocalId> = self
                .candidates
                .keys()
                .copied()
                .filter(|local| self.phi_results.contains_key(&(succ, *local)))
                .collect();
            phi_locals.sort_unstable();
            for local in phi_locals {
                let value = self
                    .stacks
                    .get(&local)
                    .and_then(|stack| stack.last().cloned())
                    .unwrap_or_else(|| Operand::Copy(Place::local(local)));
                self.phi_incoming
                    .entry((succ, local))
                    .or_default()
                    .push((block, value));
            }
        }

        // Recurse over dominator-tree children.
        let child_count = self.dominance.children[block].len();
        for index in 0..child_count {
            let child = self.dominance.children[block][index];
            self.rename_block(child, blocks);
        }

        // Pop definitions introduced in this block.
        for local in pushed.into_iter().rev() {
            if let Some(stack) = self.stacks.get_mut(&local) {
                stack.pop();
            }
        }
    }
}

/// Promotes non-escaping whole-local slots of `function` to SSA values.
///
/// Locals that are address-taken, projected through a place, or only exist as
/// `unit`/`never` are left in their slot form. Definitions become fresh
/// temporaries and merge points receive `Phi` assignments.
pub fn mem2reg_function(function: &mut Function) {
    if function.blocks.is_empty() {
        return;
    }

    // Functions that already carry phi nodes have been lifted; treat their
    // phi edges as SSA and avoid re-running promotion on them.
    if function.blocks.iter().any(|block| {
        block.statements.iter().any(|statement| {
            matches!(
                statement,
                Statement::Assign {
                    value: Rvalue::Phi(_),
                    ..
                }
            )
        })
    }) {
        return;
    }

    let block_count = function.blocks.len();
    let mut disqualified: HashSet<LocalId> = HashSet::new();
    let mut block_defs: Vec<HashSet<LocalId>> = vec![HashSet::new(); block_count];

    // First pass: find candidates, def blocks and disqualify projected or
    // address-taken locals.
    for (block_index, block) in function.blocks.iter().enumerate() {
        for statement in &block.statements {
            match statement {
                Statement::Assign { place, value, .. } => {
                    if let Some(local) = whole_local(place) {
                        block_defs[block_index].insert(local);
                        if matches!(value, Rvalue::Phi(_)) {
                            // Already an SSA phi result; keep it stable if the
                            // pass is run more than once.
                            disqualified.insert(local);
                        }
                    } else {
                        disqualified.insert(place.local);
                        visit_place_projection_operands(place, &mut |index_place, _| {
                            if whole_local(index_place).is_none() {
                                disqualified.insert(index_place.local);
                            }
                        });
                    }
                    visit_rvalue_places(value, |place, disqualify| {
                        if disqualify || whole_local(place).is_none() {
                            disqualified.insert(place.local);
                        }
                    });
                }
                Statement::Nop { .. } => {}
            }
        }
        visit_terminator_operands(block.terminator.as_ref(), |operand| {
            if let Operand::Copy(place) = operand {
                visit_place_with(place, false, &mut |place, disqualify| {
                    if disqualify || whole_local(place).is_none() {
                        disqualified.insert(place.local);
                    }
                });
            }
        });
    }

    let mut candidates: HashMap<LocalId, Candidate> = HashMap::new();
    for (local, declaration) in function.locals.iter().enumerate() {
        if declaration.is_param
            || disqualified.contains(&local)
            || !is_candidate_type(&declaration.ty)
            || declaration.name.starts_with("__ssa.")
            || declaration.name.starts_with("__phi.")
        {
            continue;
        }
        let def_blocks = block_defs
            .iter()
            .enumerate()
            .filter_map(|(block, defs)| defs.contains(&local).then_some(block))
            .collect::<HashSet<_>>();
        if def_blocks.is_empty() {
            continue;
        }
        candidates.insert(
            local,
            Candidate {
                ty: declaration.ty.clone(),
                def_blocks,
            },
        );
    }

    if candidates.is_empty() {
        return;
    }

    // Block-level use/def sets for pruned phi placement and liveness.
    let mut block_use: Vec<HashSet<LocalId>> = vec![HashSet::new(); block_count];
    let mut block_kill: Vec<HashSet<LocalId>> = vec![HashSet::new(); block_count];
    for (block_index, block) in function.blocks.iter().enumerate() {
        let mut defined_here: HashSet<LocalId> = HashSet::new();
        for statement in &block.statements {
            if let Statement::Assign { place, value, .. } = statement {
                // Reads in the RHS and destination index operands are
                // evaluated before the destination is written.
                visit_rvalue_places(value, |place, _| {
                    if candidates.contains_key(&place.local) && !defined_here.contains(&place.local)
                    {
                        block_use[block_index].insert(place.local);
                    }
                });
                visit_place_projection_operands(place, &mut |place, _| {
                    if candidates.contains_key(&place.local) && !defined_here.contains(&place.local)
                    {
                        block_use[block_index].insert(place.local);
                    }
                });
                if let Some(local) = whole_local(place) {
                    defined_here.insert(local);
                    block_kill[block_index].insert(local);
                }
            }
        }
        visit_terminator_operands(block.terminator.as_ref(), |operand| {
            if let Operand::Copy(place) = operand {
                visit_place_with(place, false, &mut |place, _| {
                    if candidates.contains_key(&place.local) && !defined_here.contains(&place.local)
                    {
                        block_use[block_index].insert(place.local);
                    }
                });
            }
        });
    }

    let succs = function
        .blocks
        .iter()
        .map(|block| successors(block.terminator.as_ref()))
        .collect::<Vec<_>>();
    let mut live_in = block_use.clone();
    loop {
        let mut changed = false;
        for block in (0..block_count).rev() {
            let mut next = block_use[block].clone();
            for succ in &succs[block] {
                for local in &live_in[*succ] {
                    if !block_kill[block].contains(local) && next.insert(*local) {
                        // inserted
                    }
                }
            }
            if next != live_in[block] {
                live_in[block] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Drop candidates that are never live-in anywhere; they are pure dead
    // stores and simplification will remove them.
    let live_locals: HashSet<LocalId> =
        live_in.iter().flat_map(|set| set.iter().copied()).collect();
    candidates.retain(|local, _| live_locals.contains(local));
    if candidates.is_empty() {
        return;
    }

    let dominance = compute_dominance(function);

    // Determine which blocks need phi nodes for each candidate.
    let mut phi_blocks: HashMap<LocalId, HashSet<BlockId>> = HashMap::new();
    for (local, candidate) in &candidates {
        let mut worklist: Vec<BlockId> = candidate.def_blocks.iter().copied().collect();
        let mut queued: HashSet<BlockId> = worklist.iter().copied().collect();
        let mut placed: HashSet<BlockId> = HashSet::new();
        while let Some(block) = worklist.pop() {
            for frontier_block in &dominance.frontier[block] {
                if !live_in[*frontier_block].contains(local) {
                    continue;
                }
                if placed.insert(*frontier_block)
                    && !candidate.def_blocks.contains(frontier_block)
                    && queued.insert(*frontier_block)
                {
                    worklist.push(*frontier_block);
                }
            }
        }
        if !placed.is_empty() {
            phi_blocks.insert(*local, placed);
        }
    }

    // Allocate locals for phi results and remember insertion points.
    let mut phi_results: HashMap<(BlockId, LocalId), LocalId> = HashMap::new();
    let mut new_locals: Vec<LocalDecl> = Vec::new();
    let mut counter = 0usize;
    for (local, blocks) in &phi_blocks {
        let mut sorted: Vec<BlockId> = blocks.iter().copied().collect();
        sorted.sort_unstable();
        for block in sorted {
            let ty = candidates[local].ty.clone();
            let name = format!("__phi.{local}.{counter}");
            counter += 1;
            let id = function.locals.len() + new_locals.len();
            new_locals.push(LocalDecl {
                name,
                ty,
                mutable: false,
                is_param: false,
            });
            phi_results.insert((block, *local), id);
        }
    }

    let preds = predecessors(function);
    let mut blocks = std::mem::take(&mut function.blocks);
    let original_locals = function.locals.len();
    let mut stacks: HashMap<LocalId, Vec<Operand>> = candidates
        .keys()
        .map(|local| (*local, Vec::new()))
        .collect();
    let mut phi_incoming: HashMap<(BlockId, LocalId), Vec<(BlockId, Operand)>> = HashMap::new();

    {
        let mut state = RenameState {
            candidates: &candidates,
            dominance: &dominance,
            phi_results: &phi_results,
            stacks: &mut stacks,
            phi_incoming: &mut phi_incoming,
            new_locals: &mut new_locals,
            original_locals,
            def_counter: 0,
            block_count,
        };
        // Run renaming from the entry block. Unreachable blocks are left alone.
        state.rename_block(function.entry, &mut blocks);
    }

    // Insert phi statements at the beginning of their blocks.
    for ((block, local), operands) in phi_incoming {
        if let Some(result) = phi_results.get(&(block, local)) {
            let span = blocks
                .get(block)
                .and_then(|item| item.statements.first())
                .map_or_default(Statement::span);
            let mut edges = operands;
            for pred in &preds[block] {
                if !edges.iter().any(|(existing, _)| existing == pred) {
                    edges.push((*pred, Operand::Copy(Place::local(local))));
                }
            }
            if let Some(item) = blocks.get_mut(block) {
                item.statements.insert(
                    0,
                    Statement::Assign {
                        span,
                        place: Place::local(*result),
                        value: Rvalue::Phi(edges),
                    },
                );
            }
        }
    }

    function.blocks = blocks;
    function.locals.extend(new_locals);
}

// ---------------------------------------------------------------------------
// Simplification
// ---------------------------------------------------------------------------

fn address_taken_locals(function: &Function) -> HashSet<LocalId> {
    let mut taken = HashSet::new();
    for block in &function.blocks {
        for statement in &block.statements {
            if let Statement::Assign { value, .. } = statement {
                visit_rvalue_places(value, |place, disqualify| {
                    if disqualify {
                        taken.insert(place.local);
                    }
                });
            }
        }
    }
    taken
}

fn resolve_operand(operand: &Operand, known: &HashMap<LocalId, Operand>) -> Operand {
    if let Operand::Copy(place) = operand {
        if let Some(local) = whole_local(place) {
            if let Some(replacement) = known.get(&local) {
                return replacement.clone();
            }
        }
    }
    operand.clone()
}

fn resolve_place_read(place: &Place, known: &HashMap<LocalId, Operand>) -> Place {
    if let Some(local) = whole_local(place) {
        if let Some(Operand::Copy(replacement)) = known.get(&local) {
            return replacement.clone();
        }
    }
    place.clone()
}

fn rewrite_place_known(place: &mut Place, known: &HashMap<LocalId, Operand>) {
    for projection in &mut place.projections {
        if let Projection::Index(operand) = projection {
            if let Operand::Copy(index_place) = operand {
                rewrite_place_known(index_place, known);
            }
            *operand = resolve_operand(operand, known);
        }
    }
}

fn rewrite_operand_known(operand: &mut Operand, known: &HashMap<LocalId, Operand>) {
    if let Operand::Copy(place) = operand {
        if whole_local(place).is_some() {
            *operand = resolve_operand(operand, known);
        } else {
            rewrite_place_known(place, known);
        }
    }
}

fn rewrite_rvalue_known(value: &mut Rvalue, known: &HashMap<LocalId, Operand>) {
    let operand = |item: &mut Operand| rewrite_operand_known(item, known);
    match value {
        Rvalue::Use(item)
        | Rvalue::Unary { operand: item, .. }
        | Rvalue::Cast { operand: item, .. }
        | Rvalue::WrapProtocol { operand: item, .. }
        | Rvalue::ProtocolTag(item)
        | Rvalue::UnwrapProtocol { operand: item, .. } => operand(item),
        Rvalue::Binary { left, right, .. } => {
            operand(left);
            operand(right);
        }
        Rvalue::Call { callee, args } => {
            match callee {
                Callee::Function(_) | Callee::Intrinsic(_) => {}
                Callee::Method { receiver, .. } => operand(receiver),
                Callee::Indirect(item) => operand(item),
            }
            for arg in args {
                operand(arg);
            }
        }
        Rvalue::Aggregate { fields, .. } => {
            for field in fields {
                operand(field);
            }
        }
        Rvalue::Discriminant(place) => {
            *place = resolve_place_read(place, known);
            rewrite_place_known(place, known);
        }
        Rvalue::Closure { captures, .. } => {
            for (_, capture) in captures {
                operand(capture);
            }
        }
        Rvalue::Phi(edges) => {
            for (_, edge) in edges {
                operand(edge);
            }
        }
        Rvalue::AddressOf { place, .. } => {
            rewrite_place_known(place, known);
        }
        Rvalue::SizeOf(_) | Rvalue::AlignOf(_) => {}
    }
}

fn rewrite_terminator_known(
    terminator: &mut Option<Terminator>,
    known: &HashMap<LocalId, Operand>,
) {
    match terminator {
        Some(Terminator::If { cond, .. }) => *cond = resolve_operand(cond, known),
        Some(Terminator::SwitchInt { discr, .. }) => *discr = resolve_operand(discr, known),
        Some(Terminator::Return(Some(value))) => *value = resolve_operand(value, known),
        _ => {}
    }
}

fn invalidate_known(known: &mut HashMap<LocalId, Operand>, local: LocalId) {
    known.remove(&local);
    known.retain(|_, value| match value {
        Operand::Copy(place) => place.local != local,
        Operand::Const(_) => true,
    });
}

/// Block-local copy propagation and dead assignment elimination.
pub fn simplify_function(function: &mut Function) {
    if function.blocks.is_empty() {
        return;
    }

    // Block-local copy propagation.
    let taken = address_taken_locals(function);
    for block in &mut function.blocks {
        let mut known: HashMap<LocalId, Operand> = HashMap::new();
        for statement in &mut block.statements {
            if let Statement::Assign { place, value, .. } = statement {
                rewrite_rvalue_known(value, &known);
                rewrite_place_known(place, &known);
                if let Some(local) = whole_local(place) {
                    invalidate_known(&mut known, local);
                    if !taken.contains(&local) {
                        if let Rvalue::Use(operand) = value {
                            let eligible = match operand {
                                Operand::Const(_) => true,
                                Operand::Copy(source) => {
                                    whole_local(source).is_some_and(|source_local| {
                                        source_local != local && !taken.contains(&source_local)
                                    })
                                }
                            };
                            if eligible {
                                known.insert(local, operand.clone());
                            }
                        }
                    }
                } else {
                    invalidate_known(&mut known, place.local);
                }
            }
        }
        rewrite_terminator_known(&mut block.terminator, &known);
    }

    eliminate_dead_assignments(function);
}

fn rvalue_pure(value: &Rvalue) -> bool {
    !matches!(
        value,
        Rvalue::Call { .. } | Rvalue::Closure { .. } | Rvalue::WrapProtocol { .. }
    )
}

fn operand_local(operand: &Operand) -> Option<LocalId> {
    match operand {
        Operand::Copy(place) => Some(place.local),
        Operand::Const(_) => None,
    }
}

fn rvalue_reads(value: &Rvalue, reads: &mut HashSet<LocalId>) {
    visit_rvalue_places(value, |place, _| {
        reads.insert(place.local);
    });
}

fn place_projection_reads(place: &Place, reads: &mut HashSet<LocalId>) {
    visit_place_projection_operands(place, &mut |index_place, _| {
        reads.insert(index_place.local);
    });
}

fn terminator_reads(terminator: Option<&Terminator>, reads: &mut HashSet<LocalId>) {
    visit_terminator_operands(terminator, |operand| {
        if let Some(local) = operand_local(operand) {
            reads.insert(local);
        }
    });
}

fn eliminate_dead_assignments(function: &mut Function) {
    let block_count = function.blocks.len();
    let taken = address_taken_locals(function);
    let succs = function
        .blocks
        .iter()
        .map(|block| successors(block.terminator.as_ref()))
        .collect::<Vec<_>>();

    let mut live_in: Vec<HashSet<LocalId>> = vec![HashSet::new(); block_count];
    let mut live_out: Vec<HashSet<LocalId>> = vec![HashSet::new(); block_count];

    loop {
        let mut changed = false;
        for block in (0..block_count).rev() {
            let mut out = HashSet::new();
            for succ in &succs[block] {
                if let Some(item) = live_in.get(*succ) {
                    out.extend(item.iter().copied());
                }
            }
            let mut current = out.clone();
            terminator_reads(function.blocks[block].terminator.as_ref(), &mut current);
            for statement in function.blocks[block].statements.iter().rev() {
                if let Statement::Assign { place, value, .. } = statement {
                    let mut reads = HashSet::new();
                    place_projection_reads(place, &mut reads);
                    rvalue_reads(value, &mut reads);
                    current.extend(reads);
                    if whole_local(place).is_some() {
                        current.remove(&place.local);
                    } else {
                        current.insert(place.local);
                    }
                }
            }
            if current != live_in[block] || out != live_out[block] {
                live_in[block] = current;
                live_out[block] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    for (block, block_live_out) in live_out.iter().enumerate() {
        let mut live = block_live_out.clone();
        terminator_reads(function.blocks[block].terminator.as_ref(), &mut live);
        let statements = std::mem::take(&mut function.blocks[block].statements);
        let mut kept_reversed = Vec::with_capacity(statements.len());
        for statement in statements.into_iter().rev() {
            if let Statement::Assign { place, value, .. } = &statement {
                let whole = whole_local(place);
                if let Some(local) = whole {
                    if !live.contains(&local) && !taken.contains(&local) && rvalue_pure(value) {
                        // Dead assignment. Address-taken locals are observed
                        // through pointers, so their stores are never removed.
                        continue;
                    }
                }
                let mut reads = HashSet::new();
                place_projection_reads(place, &mut reads);
                rvalue_reads(value, &mut reads);
                live.extend(reads);
                if let Some(local) = whole {
                    live.remove(&local);
                } else {
                    live.insert(place.local);
                }
            }
            kept_reversed.push(statement);
        }
        kept_reversed.reverse();
        function.blocks[block].statements = kept_reversed;
    }
}
