//! Aurora Core standard library: strings, arrays, maps, sets, math, I/O and
//! cooperative channels, exposed to bytecode as native functions.
//!
//! Every function is registered in the VM global namespace. Namespaced
//! functions use `::` (for example `math::sqrt`, `str::upper`, `map::new`) and
//! are resolved by the compiler as ordinary global paths.

// The `NativeFn` ABI always returns `Result<Value, VmError>` even for
// infallible builtins, so this lint does not apply to native implementations.
#![allow(clippy::unnecessary_wraps)]

use crate::value::{Channel, MapKey, Value};
use crate::vm::{Vm, VmError};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Registers every standard library function on `vm`.
pub fn register(vm: &mut Vm) {
    register_core(vm);
    register_math(vm);
    register_strings(vm);
    register_arrays(vm);
    register_maps(vm);
    register_sets(vm);
    register_io(vm);
    register_time(vm);
    register_channels(vm);
    register_ptr(vm);
    register_bit(vm);
    register_cpu(vm);
}

fn register_core(vm: &mut Vm) {
    vm.define_native("clock", Some(0), native_clock);
    vm.define_native("alloc", Some(1), native_alloc);
    vm.define_native("free", Some(1), native_free);
    vm.define_native("mem::copy", Some(3), native_mem_copy);
    vm.define_native("mem::fill", Some(3), native_mem_fill);
    vm.define_native("len", Some(1), native_len);
    vm.define_native("push", Some(2), native_array_push);
    vm.define_native("pop", Some(1), native_array_pop);
    vm.define_native("assert", None, native_assert);
    vm.define_native("assert_eq", Some(2), native_assert_eq);
    vm.define_native("println", None, native_println);
    vm.define_native("print", None, native_print);
}

fn register_math(vm: &mut Vm) {
    vm.define_native("math::abs", Some(1), native_math_abs);
    vm.define_native("math::min", Some(2), native_math_min);
    vm.define_native("math::max", Some(2), native_math_max);
    vm.define_native("math::pow", Some(2), native_math_pow);
    vm.define_native("math::sqrt", Some(1), native_math_sqrt);
    vm.define_native("math::floor", Some(1), native_math_floor);
    vm.define_native("math::ceil", Some(1), native_math_ceil);
    vm.define_native("math::round", Some(1), native_math_round);
    vm.define_native("math::sin", Some(1), native_math_sin);
    vm.define_native("math::cos", Some(1), native_math_cos);
    vm.define_native("math::tan", Some(1), native_math_tan);
    vm.define_native("math::log", Some(1), native_math_log);
    vm.define_native("math::exp", Some(1), native_math_exp);
    vm.define_native("math::pi", Some(0), native_math_pi);
    vm.define_native("math::rand", Some(0), native_math_rand);
    vm.define_native("math::rand_int", Some(2), native_math_rand_int);
}

fn register_strings(vm: &mut Vm) {
    vm.define_native("str::len", Some(1), native_str_len);
    vm.define_native("str::is_empty", Some(1), native_str_is_empty);
    vm.define_native("str::upper", Some(1), native_str_upper);
    vm.define_native("str::lower", Some(1), native_str_lower);
    vm.define_native("str::trim", Some(1), native_str_trim);
    vm.define_native("str::contains", Some(2), native_str_contains);
    vm.define_native("str::starts_with", Some(2), native_str_starts_with);
    vm.define_native("str::ends_with", Some(2), native_str_ends_with);
    vm.define_native("str::replace", Some(3), native_str_replace);
    vm.define_native("str::split", Some(2), native_str_split);
    vm.define_native("str::lines", Some(1), native_str_lines);
    vm.define_native("str::join", Some(2), native_str_join);
    vm.define_native("str::index_of", Some(2), native_str_index_of);
    vm.define_native("str::substring", Some(3), native_str_substring);
    vm.define_native("str::repeat", Some(2), native_str_repeat);
    vm.define_native("str::chars", Some(1), native_str_chars);
    vm.define_native("str::char_at", Some(2), native_str_char_at);
    vm.define_native("str::parse_int", Some(1), native_str_parse_int);
    vm.define_native("str::parse_float", Some(1), native_str_parse_float);
    vm.define_native("str::from", Some(1), native_str_from);
}

fn register_arrays(vm: &mut Vm) {
    vm.define_native("array::new", Some(0), native_array_new);
    vm.define_native("array::len", Some(1), native_array_len);
    vm.define_native("array::push", Some(2), native_array_push);
    vm.define_native("array::pop", Some(1), native_array_pop);
    vm.define_native("array::get", Some(2), native_array_get);
    vm.define_native("array::set", Some(3), native_array_set);
    vm.define_native("array::insert", Some(3), native_array_insert);
    vm.define_native("array::remove", Some(2), native_array_remove);
    vm.define_native("array::sort", Some(1), native_array_sort);
    vm.define_native("array::reverse", Some(1), native_array_reverse);
    vm.define_native("array::slice", Some(3), native_array_slice);
    vm.define_native("array::contains", Some(2), native_array_contains);
    vm.define_native("array::index_of", Some(2), native_array_index_of);
    vm.define_native("array::sum", Some(1), native_array_sum);
    vm.define_native("array::min", Some(1), native_array_min);
    vm.define_native("array::max", Some(1), native_array_max);
    vm.define_native("array::clear", Some(1), native_array_clear);
    vm.define_native("array::concat", Some(2), native_array_concat);
}

fn register_maps(vm: &mut Vm) {
    vm.define_native("map::new", Some(0), native_map_new);
    vm.define_native("map::set", Some(3), native_map_set);
    vm.define_native("map::get", Some(2), native_map_get);
    vm.define_native("map::get_or", Some(3), native_map_get_or);
    vm.define_native("map::has", Some(2), native_map_has);
    vm.define_native("map::remove", Some(2), native_map_remove);
    vm.define_native("map::len", Some(1), native_map_len);
    vm.define_native("map::keys", Some(1), native_map_keys);
    vm.define_native("map::values", Some(1), native_map_values);
    vm.define_native("map::clear", Some(1), native_map_clear);
}

fn register_sets(vm: &mut Vm) {
    vm.define_native("set::new", Some(0), native_set_new);
    vm.define_native("set::add", Some(2), native_set_add);
    vm.define_native("set::has", Some(2), native_set_has);
    vm.define_native("set::remove", Some(2), native_set_remove);
    vm.define_native("set::len", Some(1), native_set_len);
    vm.define_native("set::values", Some(1), native_set_values);
    vm.define_native("set::clear", Some(1), native_set_clear);
}

fn register_io(vm: &mut Vm) {
    vm.define_native("io::read_file", Some(1), native_io_read_file);
    vm.define_native("io::write_file", Some(2), native_io_write_file);
    vm.define_native("io::append_file", Some(2), native_io_append_file);
    vm.define_native("io::file_exists", Some(1), native_io_file_exists);
    vm.define_native("io::remove_file", Some(1), native_io_remove_file);
    vm.define_native("io::read_line", Some(0), native_io_read_line);
    vm.define_native("io::eprint", None, native_io_eprint);
    vm.define_native("io::eprintln", None, native_io_eprintln);
    vm.define_native("io::env", Some(1), native_io_env);
    vm.define_native("io::color", Some(2), native_io_color);
}

fn register_time(vm: &mut Vm) {
    vm.define_native("time::now", Some(0), native_time_now);
    vm.define_native("time::sleep_ms", Some(1), native_time_sleep_ms);
    vm.define_native("time::elapsed", Some(0), native_clock);
}

fn register_ptr(vm: &mut Vm) {
    vm.define_native("ptr::null", Some(0), native_ptr_null);
    vm.define_native("ptr::is_null", Some(1), native_ptr_is_null);
    vm.define_native("ptr::offset", Some(2), native_ptr_offset);
    vm.define_native("ptr::read_i64", Some(1), native_ptr_read_i64);
    vm.define_native("ptr::write_i64", Some(2), native_ptr_write_i64);
    vm.define_native("ptr::read_u64", Some(1), native_ptr_read_u64);
    vm.define_native("ptr::write_u64", Some(2), native_ptr_write_u64);
    vm.define_native("ptr::read_f64", Some(1), native_ptr_read_f64);
    vm.define_native("ptr::write_f64", Some(2), native_ptr_write_f64);
    vm.define_native("ptr::read_u8", Some(1), native_ptr_read_u8);
    vm.define_native("ptr::write_u8", Some(2), native_ptr_write_u8);
    vm.define_native("ptr::read_cstr", Some(1), native_ptr_read_cstr);
    vm.define_native("ptr::write_cstr", Some(2), native_ptr_write_cstr);
}

fn register_bit(vm: &mut Vm) {
    vm.define_native("bit::and", Some(2), native_bit_and);
    vm.define_native("bit::or", Some(2), native_bit_or);
    vm.define_native("bit::xor", Some(2), native_bit_xor);
    vm.define_native("bit::not", Some(1), native_bit_not);
    vm.define_native("bit::shl", Some(2), native_bit_shl);
    vm.define_native("bit::shr", Some(2), native_bit_shr);
    vm.define_native("bit::rotl", Some(2), native_bit_rotl);
    vm.define_native("bit::rotr", Some(2), native_bit_rotr);
    vm.define_native("bit::count_ones", Some(1), native_bit_count_ones);
    vm.define_native("bit::leading_zeros", Some(1), native_bit_leading_zeros);
    vm.define_native("bit::trailing_zeros", Some(1), native_bit_trailing_zeros);
    vm.define_native("bit::swap_bytes", Some(1), native_bit_swap_bytes);
    vm.define_native("bit::to_hex", Some(1), native_bit_to_hex);
    vm.define_native("bit::from_hex", Some(1), native_bit_from_hex);
}

fn register_cpu(vm: &mut Vm) {
    vm.define_native("cpu::cores", Some(0), native_cpu_cores);
    vm.define_native("cpu::arch", Some(0), native_cpu_arch);
    vm.define_native("cpu::os", Some(0), native_cpu_os);
    vm.define_native("cpu::page_size", Some(0), native_cpu_page_size);
    vm.define_native("cpu::volatile_read", Some(1), native_ptr_read_i64);
    vm.define_native("cpu::volatile_write", Some(2), native_ptr_write_i64);
}

fn register_channels(vm: &mut Vm) {
    vm.define_native("channel::new", Some(0), native_channel_new);
    vm.define_native("channel::send", Some(2), native_channel_send);
    vm.define_native("channel::recv", Some(1), native_channel_recv);
    vm.define_native("channel::try_recv", Some(1), native_channel_recv);
    vm.define_native("channel::close", Some(1), native_channel_close);
    vm.define_native("channel::len", Some(1), native_channel_len);
    vm.define_native("channel::is_closed", Some(1), native_channel_is_closed);
}

// =============================================================================
// Argument helpers
// =============================================================================

fn arg(args: &[Value], index: usize) -> Result<&Value, VmError> {
    args.get(index).ok_or(VmError::InvalidArity {
        expected: index + 1,
        found: args.len(),
    })
}

fn as_string(value: &Value) -> Result<String, VmError> {
    match value {
        Value::String(s) => Ok((**s).clone()),
        other => Err(type_error("string", other)),
    }
}

fn as_int(value: &Value) -> Result<i64, VmError> {
    value.as_int()
}

fn as_float(value: &Value) -> Result<f64, VmError> {
    value.as_float()
}

fn as_array(value: &Value) -> Result<Rc<RefCell<Vec<Value>>>, VmError> {
    match value {
        Value::Array(arr) => Ok(Rc::clone(arr)),
        other => Err(type_error("array", other)),
    }
}

fn as_map(value: &Value) -> Result<Rc<RefCell<HashMap<MapKey, Value>>>, VmError> {
    match value {
        Value::Map(map) => Ok(Rc::clone(map)),
        other => Err(type_error("map", other)),
    }
}

fn as_set(value: &Value) -> Result<Rc<RefCell<HashSet<MapKey>>>, VmError> {
    match value {
        Value::Set(set) => Ok(Rc::clone(set)),
        other => Err(type_error("set", other)),
    }
}

fn as_channel(value: &Value) -> Result<Rc<RefCell<Channel>>, VmError> {
    match value {
        Value::Channel(ch) => Ok(Rc::clone(ch)),
        other => Err(type_error("channel", other)),
    }
}

fn type_error(expected: &'static str, value: &Value) -> VmError {
    VmError::TypeMismatch {
        expected,
        found: value.type_name(),
    }
}

fn runtime_error(message: impl Into<String>) -> VmError {
    VmError::RuntimeError(message.into())
}

// =============================================================================
// Core
// =============================================================================

fn native_clock(vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_precision_loss)]
    let elapsed = vm.start_time.elapsed().as_secs_f64();
    Ok(Value::Float(elapsed))
}

fn native_alloc(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let size = as_int(arg(args, 0)?)? as usize;
    let ptr = vm.memory.allocate(size, 8);
    Ok(Value::Pointer(ptr))
}

fn native_free(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    vm.memory.free(ptr);
    Ok(Value::Nil)
}

fn native_mem_copy(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let dst = as_int(arg(args, 0)?)? as usize;
    let src = as_int(arg(args, 1)?)? as usize;
    let len = as_int(arg(args, 2)?)? as usize;
    for offset in 0..len {
        let byte = vm.memory.read_u8(src + offset)?;
        vm.memory.write_u8(dst + offset, byte)?;
    }
    Ok(Value::Nil)
}

fn native_mem_fill(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let dst = as_int(arg(args, 0)?)? as usize;
    let byte = as_int(arg(args, 1)?)? as u8;
    let len = as_int(arg(args, 2)?)? as usize;
    for offset in 0..len {
        vm.memory.write_u8(dst + offset, byte)?;
    }
    Ok(Value::Nil)
}

fn native_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let len = match arg(args, 0)? {
        Value::String(s) => s.chars().count(),
        Value::Array(arr) => arr.borrow().len(),
        Value::Map(map) => map.borrow().len(),
        Value::Set(set) => set.borrow().len(),
        Value::Channel(ch) => ch.borrow().queue.len(),
        other => return Err(type_error("string, array, map, set or channel", other)),
    };
    Ok(Value::Int(len as i64))
}

fn native_assert(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    if args.is_empty() {
        return Err(VmError::InvalidArity {
            expected: 1,
            found: 0,
        });
    }
    if !args[0].is_truthy() {
        let msg = args
            .get(1)
            .map_or_else(|| "assertion failed".into(), ToString::to_string);
        return Err(VmError::AssertionFailed(msg));
    }
    Ok(Value::Bool(true))
}

fn native_assert_eq(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    if arg(args, 0)? != arg(args, 1)? {
        let msg = format!("assert_eq failed: {} != {}", arg(args, 0)?, arg(args, 1)?);
        return Err(VmError::AssertionFailed(msg));
    }
    Ok(Value::Bool(true))
}

fn join_arguments(args: &[Value]) -> String {
    args.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

fn native_println(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    vm.println_output(&join_arguments(args));
    Ok(Value::Nil)
}

fn native_print(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    vm.print_output(&join_arguments(args));
    Ok(Value::Nil)
}

// =============================================================================
// Math
// =============================================================================

fn native_math_abs(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    match arg(args, 0)? {
        Value::Int(i) => match i.checked_abs() {
            Some(abs) => Ok(Value::Int(abs)),
            None => Ok(Value::Float(9_223_372_036_854_775_808.0)),
        },
        Value::Float(f) => Ok(Value::Float(f.abs())),
        other => Err(type_error("number", other)),
    }
}

fn native_math_min(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    match (arg(args, 0)?, arg(args, 1)?) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a.min(b))),
        (a, b) => Ok(Value::Float(as_float(a)?.min(as_float(b)?))),
    }
}

fn native_math_max(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    match (arg(args, 0)?, arg(args, 1)?) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a.max(b))),
        (a, b) => Ok(Value::Float(as_float(a)?.max(as_float(b)?))),
    }
}

fn native_math_pow(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let base = as_float(arg(args, 0)?)?;
    let exponent = as_float(arg(args, 1)?)?;
    Ok(Value::Float(base.powf(exponent)))
}

fn native_math_sqrt(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.sqrt()))
}

fn native_math_floor(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.floor()))
}

fn native_math_ceil(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.ceil()))
}

fn native_math_round(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.round()))
}

fn native_math_sin(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.sin()))
}

fn native_math_cos(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.cos()))
}

fn native_math_tan(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.tan()))
}

fn native_math_log(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.ln()))
}

fn native_math_exp(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(as_float(arg(args, 0)?)?.exp()))
}

fn native_math_pi(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Float(std::f64::consts::PI))
}

fn native_math_rand(vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_precision_loss)]
    let value = (vm.next_random_u64() >> 11) as f64 / 9_007_199_254_740_992.0;
    Ok(Value::Float(value))
}

fn native_math_rand_int(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let min = as_int(arg(args, 0)?)?;
    let max = as_int(arg(args, 1)?)?;
    if min > max {
        return Err(runtime_error("rand_int: min must be <= max"));
    }
    let span = max.wrapping_sub(min).wrapping_add(1);
    if span <= 0 {
        return Ok(Value::Int(vm.next_random_u64() as i64));
    }
    #[allow(clippy::cast_possible_wrap)]
    let offset = (vm.next_random_u64() % span as u64) as i64;
    Ok(Value::Int(min.wrapping_add(offset)))
}

// =============================================================================
// Strings
// =============================================================================

fn native_str_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let len = as_string(arg(args, 0)?)?.chars().count() as i64;
    Ok(Value::Int(len))
}

fn native_str_is_empty(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Bool(as_string(arg(args, 0)?)?.is_empty()))
}

fn native_str_upper(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(as_string(arg(args, 0)?)?.to_uppercase()))
}

fn native_str_lower(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(as_string(arg(args, 0)?)?.to_lowercase()))
}

fn native_str_trim(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(as_string(arg(args, 0)?)?.trim().to_string()))
}

fn native_str_contains(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let haystack = as_string(arg(args, 0)?)?;
    let needle = as_string(arg(args, 1)?)?;
    Ok(Value::Bool(haystack.contains(&needle)))
}

fn native_str_starts_with(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let prefix = as_string(arg(args, 1)?)?;
    Ok(Value::Bool(text.starts_with(&prefix)))
}

fn native_str_ends_with(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let suffix = as_string(arg(args, 1)?)?;
    Ok(Value::Bool(text.ends_with(&suffix)))
}

fn native_str_replace(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let from = as_string(arg(args, 1)?)?;
    let to = as_string(arg(args, 2)?)?;
    Ok(Value::from(text.replace(&from, &to)))
}

fn native_str_split(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let separator = as_string(arg(args, 1)?)?;
    let parts = if separator.is_empty() {
        text.chars()
            .map(|ch| Value::from(ch.to_string()))
            .collect::<Vec<_>>()
    } else {
        text.split(&separator).map(Value::from).collect()
    };
    Ok(Value::Array(Rc::new(RefCell::new(parts))))
}

fn native_str_lines(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let lines = text.lines().map(Value::from).collect::<Vec<_>>();
    Ok(Value::Array(Rc::new(RefCell::new(lines))))
}

fn native_str_join(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let separator = as_string(arg(args, 1)?)?;
    let joined = array
        .borrow()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(&separator);
    Ok(Value::from(joined))
}

fn native_str_index_of(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let needle = as_string(arg(args, 1)?)?;
    let index = text.find(&needle).map_or(-1, |byte_index| {
        #[allow(clippy::cast_possible_wrap)]
        let chars = text[..byte_index].chars().count() as i64;
        chars
    });
    Ok(Value::Int(index))
}

fn native_str_substring(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let start = as_int(arg(args, 1)?)?;
    let end = as_int(arg(args, 2)?)?;
    let total = text.chars().count() as i64;
    let start = start.clamp(0, total) as usize;
    let end = end.clamp(0, total) as usize;
    if start >= end {
        return Ok(Value::from(String::new()));
    }
    let slice: String = text.chars().skip(start).take(end - start).collect();
    Ok(Value::from(slice))
}

fn native_str_repeat(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let count = as_int(arg(args, 1)?)?;
    if count < 0 {
        return Err(runtime_error("repeat: count must be non-negative"));
    }
    let count = count as usize;
    if count > 1_000_000 {
        return Err(runtime_error("repeat: count is unreasonably large"));
    }
    Ok(Value::from(text.repeat(count)))
}

fn native_str_chars(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let chars = as_string(arg(args, 0)?)?
        .chars()
        .map(|ch| Value::from(ch.to_string()))
        .collect::<Vec<_>>();
    Ok(Value::Array(Rc::new(RefCell::new(chars))))
}

fn native_str_char_at(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let index = as_int(arg(args, 1)?)?;
    let ch = if index < 0 {
        None
    } else {
        text.chars().nth(index as usize)
    };
    ch.map_or(Ok(Value::Nil), |ch| Ok(Value::from(ch.to_string())))
}

fn native_str_parse_int(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    text.trim()
        .parse::<i64>()
        .map(Value::Int)
        .map_err(|err| runtime_error(format!("parse_int('{text}'): {err}")))
}

fn native_str_parse_float(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    text.trim()
        .parse::<f64>()
        .map(Value::Float)
        .map_err(|err| runtime_error(format!("parse_float('{text}'): {err}")))
}

fn native_str_from(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(arg(args, 0)?.to_string()))
}

// =============================================================================
// Arrays
// =============================================================================

fn native_array_new(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Array(Rc::new(RefCell::new(Vec::new()))))
}

fn native_array_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let len = as_array(arg(args, 0)?)?.borrow().len() as i64;
    Ok(Value::Int(len))
}

fn native_array_push(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    array.borrow_mut().push(arg(args, 1)?.clone());
    Ok(Value::Nil)
}

fn native_array_pop(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let value = array.borrow_mut().pop().unwrap_or(Value::Nil);
    Ok(value)
}

fn normalize_index(index: i64, len: usize) -> usize {
    if index < 0 {
        (len as i64 + index).max(0) as usize
    } else {
        index as usize
    }
}

fn native_array_get(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let items = array.borrow();
    let index = normalize_index(as_int(arg(args, 1)?)?, items.len());
    Ok(items.get(index).cloned().unwrap_or(Value::Nil))
}

fn native_array_set(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let mut items = array.borrow_mut();
    let index = normalize_index(as_int(arg(args, 1)?)?, items.len());
    if index >= items.len() {
        return Err(VmError::IndexOutOfBounds {
            index: index as i64,
            length: items.len(),
        });
    }
    items[index] = arg(args, 2)?.clone();
    Ok(Value::Nil)
}

fn native_array_insert(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let mut items = array.borrow_mut();
    let index = normalize_index(as_int(arg(args, 1)?)?, items.len());
    let index = index.min(items.len());
    items.insert(index, arg(args, 2)?.clone());
    Ok(Value::Nil)
}

fn native_array_remove(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let mut items = array.borrow_mut();
    let index = normalize_index(as_int(arg(args, 1)?)?, items.len());
    if index >= items.len() {
        return Err(VmError::IndexOutOfBounds {
            index: index as i64,
            length: items.len(),
        });
    }
    Ok(items.remove(index))
}

fn compare_values(left: &Value, right: &Value) -> Ordering {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        (Value::Int(a), Value::Float(b)) => {
            #[allow(clippy::cast_precision_loss)]
            let a = *a as f64;
            a.partial_cmp(b).unwrap_or(Ordering::Equal)
        }
        (Value::Float(a), Value::Int(b)) => {
            #[allow(clippy::cast_precision_loss)]
            let b = *b as f64;
            a.partial_cmp(&b).unwrap_or(Ordering::Equal)
        }
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => left.type_name().cmp(right.type_name()),
    }
}

fn native_array_sort(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let mut sorted = array.borrow().clone();
    sorted.sort_by(compare_values);
    *array.borrow_mut() = sorted;
    Ok(Value::Nil)
}

fn native_array_reverse(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    array.borrow_mut().reverse();
    Ok(Value::Nil)
}

fn native_array_slice(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let items = array.borrow();
    let total = items.len();
    let start = normalize_index(as_int(arg(args, 1)?)?, total).min(total);
    let end = normalize_index(as_int(arg(args, 2)?)?, total).min(total);
    let slice = if start < end {
        items[start..end].to_vec()
    } else {
        Vec::new()
    };
    Ok(Value::Array(Rc::new(RefCell::new(slice))))
}

fn native_array_contains(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let needle = arg(args, 1)?;
    let items = array.borrow();
    let found = items.iter().any(|item| item == needle);
    Ok(Value::Bool(found))
}

fn native_array_index_of(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let needle = arg(args, 1)?;
    let index = array
        .borrow()
        .iter()
        .position(|item| item == needle)
        .map_or(-1, |index| index as i64);
    Ok(Value::Int(index))
}

#[allow(clippy::cast_precision_loss)]
fn native_array_sum(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let items = array.borrow();
    let mut int_sum: i64 = 0;
    let mut float_sum: f64 = 0.0;
    let mut has_float = false;
    for item in items.iter() {
        match item {
            Value::Int(value) => {
                if has_float {
                    float_sum += *value as f64;
                } else {
                    int_sum = int_sum.wrapping_add(*value);
                }
            }
            Value::Float(value) => {
                if !has_float {
                    has_float = true;
                    float_sum = int_sum as f64;
                }
                float_sum += value;
            }
            other => return Err(type_error("number", other)),
        }
    }
    if has_float {
        Ok(Value::Float(float_sum))
    } else {
        Ok(Value::Int(int_sum))
    }
}

fn numeric_extreme(args: &[Value], want_min: bool) -> Result<Value, VmError> {
    let array = as_array(arg(args, 0)?)?;
    let items = array.borrow();
    let mut iter = items.iter();
    let first = iter.next().ok_or_else(|| runtime_error("array is empty"))?;
    let mut best = first.clone();
    for item in iter {
        let ordering = compare_values(item, &best);
        let replaces = if want_min {
            ordering == Ordering::Less
        } else {
            ordering == Ordering::Greater
        };
        if replaces {
            best = item.clone();
        }
    }
    Ok(best)
}

fn native_array_min(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    numeric_extreme(args, true)
}

fn native_array_max(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    numeric_extreme(args, false)
}

fn native_array_clear(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    as_array(arg(args, 0)?)?.borrow_mut().clear();
    Ok(Value::Nil)
}

fn native_array_concat(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let left = as_array(arg(args, 0)?)?;
    let right = as_array(arg(args, 1)?)?;
    let mut combined = left.borrow().clone();
    combined.extend(right.borrow().iter().cloned());
    Ok(Value::Array(Rc::new(RefCell::new(combined))))
}

// =============================================================================
// Maps
// =============================================================================

fn native_map_new(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Map(Rc::new(RefCell::new(HashMap::new()))))
}

fn native_map_set(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    map.borrow_mut().insert(key, arg(args, 2)?.clone());
    Ok(Value::Nil)
}

fn native_map_get(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let value = map.borrow().get(&key).cloned().unwrap_or(Value::Nil);
    Ok(value)
}

fn native_map_get_or(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let value = map
        .borrow()
        .get(&key)
        .cloned()
        .unwrap_or_else(|| arg(args, 2).cloned().unwrap_or(Value::Nil));
    Ok(value)
}

fn native_map_has(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let contains = map.borrow().contains_key(&key);
    Ok(Value::Bool(contains))
}

fn native_map_remove(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let removed = map.borrow_mut().remove(&key).unwrap_or(Value::Nil);
    Ok(removed)
}

fn native_map_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let len = as_map(arg(args, 0)?)?.borrow().len() as i64;
    Ok(Value::Int(len))
}

fn native_map_keys(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let mut keys = map
        .borrow()
        .keys()
        .map(MapKey::to_value)
        .collect::<Vec<_>>();
    keys.sort_by(compare_values);
    Ok(Value::Array(Rc::new(RefCell::new(keys))))
}

fn native_map_values(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let map = as_map(arg(args, 0)?)?;
    let entries_map = map.borrow();
    let mut entries = entries_map.iter().collect::<Vec<_>>();
    entries.sort_by_key(|(key, _)| key.to_string());
    let values = entries
        .into_iter()
        .map(|(_, value)| value.clone())
        .collect::<Vec<_>>();
    Ok(Value::Array(Rc::new(RefCell::new(values))))
}

fn native_map_clear(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    as_map(arg(args, 0)?)?.borrow_mut().clear();
    Ok(Value::Nil)
}

// =============================================================================
// Sets
// =============================================================================

fn native_set_new(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Set(Rc::new(RefCell::new(HashSet::new()))))
}

fn native_set_add(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let set = as_set(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    set.borrow_mut().insert(key);
    Ok(Value::Nil)
}

fn native_set_has(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let set = as_set(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let contains = set.borrow().contains(&key);
    Ok(Value::Bool(contains))
}

fn native_set_remove(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let set = as_set(arg(args, 0)?)?;
    let key = MapKey::from_value(arg(args, 1)?)?;
    let removed = set.borrow_mut().remove(&key);
    Ok(Value::Bool(removed))
}

fn native_set_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let len = as_set(arg(args, 0)?)?.borrow().len() as i64;
    Ok(Value::Int(len))
}

fn native_set_values(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let set = as_set(arg(args, 0)?)?;
    let mut values = set
        .borrow()
        .iter()
        .map(MapKey::to_value)
        .collect::<Vec<_>>();
    values.sort_by(compare_values);
    Ok(Value::Array(Rc::new(RefCell::new(values))))
}

fn native_set_clear(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    as_set(arg(args, 0)?)?.borrow_mut().clear();
    Ok(Value::Nil)
}

// =============================================================================
// I/O
// =============================================================================

fn io_error(operation: &str, path: &str, error: &std::io::Error) -> VmError {
    runtime_error(format!("{operation} '{path}': {error}"))
}

fn native_io_read_file(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let path = as_string(arg(args, 0)?)?;
    let content =
        std::fs::read_to_string(&path).map_err(|err| io_error("read_file", &path, &err))?;
    Ok(Value::from(content))
}

fn native_io_write_file(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let path = as_string(arg(args, 0)?)?;
    let content = as_string(arg(args, 1)?)?;
    std::fs::write(&path, content).map_err(|err| io_error("write_file", &path, &err))?;
    Ok(Value::Nil)
}

fn native_io_append_file(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let path = as_string(arg(args, 0)?)?;
    let content = as_string(arg(args, 1)?)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| io_error("append_file", &path, &err))?;
    file.write_all(content.as_bytes())
        .map_err(|err| io_error("append_file", &path, &err))?;
    Ok(Value::Nil)
}

fn native_io_file_exists(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let path = as_string(arg(args, 0)?)?;
    Ok(Value::Bool(std::path::Path::new(&path).exists()))
}

fn native_io_remove_file(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let path = as_string(arg(args, 0)?)?;
    let removed = std::fs::remove_file(&path).is_ok();
    Ok(Value::Bool(removed))
}

fn native_io_read_line(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|err| runtime_error(format!("read_line: {err}")))?;
    let trimmed = line.trim_end_matches(['\n', '\r']).to_string();
    Ok(Value::from(trimmed))
}

fn native_io_eprint(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    eprint!("{}", join_arguments(args));
    Ok(Value::Nil)
}

fn native_io_eprintln(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    eprintln!("{}", join_arguments(args));
    Ok(Value::Nil)
}

fn native_io_env(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let name = as_string(arg(args, 0)?)?;
    std::env::var(&name).map_or(Ok(Value::Nil), |value| Ok(Value::from(value)))
}

fn native_io_color(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let name = as_string(arg(args, 1)?)?.to_lowercase();
    let code = match name.as_str() {
        "black" => "30",
        "red" => "31",
        "green" => "32",
        "yellow" => "33",
        "blue" => "34",
        "magenta" => "35",
        "cyan" => "36",
        "white" => "37",
        "bright_red" => "91",
        "bright_green" => "92",
        "bright_yellow" => "93",
        "bright_blue" => "94",
        other => return Err(runtime_error(format!("unknown color '{other}'"))),
    };
    Ok(Value::from(format!("\u{1b}[{code}m{text}\u{1b}[0m")))
}

// =============================================================================
// Time
// =============================================================================

fn native_time_now(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_precision_loss)]
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64());
    Ok(Value::Float(seconds))
}

fn native_time_sleep_ms(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let millis = as_int(arg(args, 0)?)?;
    if millis > 0 {
        std::thread::sleep(Duration::from_millis(millis as u64));
    }
    Ok(Value::Nil)
}

// =============================================================================
// Cooperative channels
// =============================================================================

fn native_channel_new(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Channel(Rc::new(RefCell::new(Channel::default()))))
}

fn native_channel_send(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let channel = as_channel(arg(args, 0)?)?;
    let mut channel = channel.borrow_mut();
    if channel.closed {
        return Err(runtime_error("channel is closed"));
    }
    channel.queue.push_back(arg(args, 1)?.clone());
    Ok(Value::Nil)
}

fn native_channel_recv(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let channel = as_channel(arg(args, 0)?)?;
    let value = channel.borrow_mut().queue.pop_front().unwrap_or(Value::Nil);
    Ok(value)
}

fn native_channel_close(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    as_channel(arg(args, 0)?)?.borrow_mut().closed = true;
    Ok(Value::Nil)
}

fn native_channel_len(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let len = as_channel(arg(args, 0)?)?.borrow().queue.len() as i64;
    Ok(Value::Int(len))
}

fn native_channel_is_closed(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let closed = as_channel(arg(args, 0)?)?.borrow().closed;
    Ok(Value::Bool(closed))
}

// =============================================================================
// Raw pointers
// =============================================================================

fn native_ptr_null(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Pointer(0))
}

fn native_ptr_is_null(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Bool(arg(args, 0)?.as_ptr()? == 0))
}

fn native_ptr_offset(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let base = arg(args, 0)?.as_ptr()?;
    let offset = arg(args, 1)?.as_int()?;
    let ptr = if offset >= 0 {
        base.wrapping_add(offset as usize)
    } else {
        base.wrapping_sub(offset.unsigned_abs() as usize)
    };
    Ok(Value::Pointer(ptr))
}

fn native_ptr_read_i64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::Int(vm.memory.read_i64(ptr)?))
}

fn native_ptr_write_i64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let value = arg(args, 1)?.as_int()?;
    vm.memory.write_i64(ptr, value)?;
    Ok(Value::Int(value))
}

fn native_ptr_read_u64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::Int(vm.memory.read_u64(ptr)? as i64))
}

fn native_ptr_write_u64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let value = arg(args, 1)?.as_ptr()? as u64;
    vm.memory.write_u64(ptr, value)?;
    Ok(Value::Int(value as i64))
}

fn native_ptr_read_f64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::Float(vm.memory.read_f64(ptr)?))
}

fn native_ptr_write_f64(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let value = arg(args, 1)?.as_float()?;
    vm.memory.write_f64(ptr, value)?;
    Ok(Value::Float(value))
}

fn native_ptr_read_u8(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::Int(i64::from(vm.memory.read_u8(ptr)?)))
}

fn native_ptr_write_u8(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let value = arg(args, 1)?.as_int()? as u8;
    vm.memory.write_u8(ptr, value)?;
    Ok(Value::Int(i64::from(value)))
}

fn native_ptr_read_cstr(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::from(vm.memory.read_cstring(ptr)?))
}

fn native_ptr_write_cstr(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let text = as_string(arg(args, 1)?)?;
    vm.memory.write_cstring(ptr, &text)?;
    Ok(Value::Pointer(ptr))
}

// =============================================================================
// Bit manipulation
// =============================================================================

fn shift_amount(value: &Value) -> Result<u32, VmError> {
    let shift = value.as_int()?;
    if shift < 0 {
        return Err(runtime_error(format!(
            "shift amount must be non-negative, found {shift}"
        )));
    }
    Ok(shift as u32)
}

fn native_bit_and(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(
        arg(args, 0)?.as_int()? & arg(args, 1)?.as_int()?,
    ))
}

fn native_bit_or(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(
        arg(args, 0)?.as_int()? | arg(args, 1)?.as_int()?,
    ))
}

fn native_bit_xor(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(
        arg(args, 0)?.as_int()? ^ arg(args, 1)?.as_int()?,
    ))
}

fn native_bit_not(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(!arg(args, 0)?.as_int()?))
}

fn native_bit_shl(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0)?.as_int()?;
    Ok(Value::Int(value.wrapping_shl(shift_amount(arg(args, 1)?)?)))
}

fn native_bit_shr(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0)?.as_int()?;
    Ok(Value::Int(value.wrapping_shr(shift_amount(arg(args, 1)?)?)))
}

fn native_bit_rotl(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0)?.as_int()?;
    let shift = shift_amount(arg(args, 1)?)?;
    Ok(Value::Int(value.rotate_left(shift)))
}

fn native_bit_rotr(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0)?.as_int()?;
    let shift = shift_amount(arg(args, 1)?)?;
    Ok(Value::Int(value.rotate_right(shift)))
}

fn native_bit_count_ones(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    Ok(Value::Int(i64::from(arg(args, 0)?.as_int()?.count_ones())))
}

fn native_bit_leading_zeros(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    Ok(Value::Int(i64::from(
        arg(args, 0)?.as_int()?.leading_zeros(),
    )))
}

fn native_bit_trailing_zeros(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    Ok(Value::Int(i64::from(
        arg(args, 0)?.as_int()?.trailing_zeros(),
    )))
}

fn native_bit_swap_bytes(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(arg(args, 0)?.as_int()?.swap_bytes()))
}

fn native_bit_to_hex(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(format!("0x{:x}", arg(args, 0)?.as_int()?)))
}

fn native_bit_from_hex(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = as_string(arg(args, 0)?)?;
    let trimmed = text.trim();
    let (negative, digits) = trimmed
        .strip_prefix('-')
        .map_or((false, trimmed), |rest| (true, rest));
    let digits = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
        .unwrap_or(digits);
    let parsed = u64::from_str_radix(digits, 16)
        .map_err(|err| runtime_error(format!("from_hex('{trimmed}'): {err}")))?;
    #[allow(clippy::cast_possible_wrap)]
    let value = parsed as i64;
    Ok(Value::Int(if negative {
        value.wrapping_neg()
    } else {
        value
    }))
}

// =============================================================================
// Hardware / platform queries
// =============================================================================

fn native_cpu_cores(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    #[allow(clippy::cast_possible_wrap)]
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get) as i64;
    Ok(Value::Int(cores))
}

fn native_cpu_arch(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(std::env::consts::ARCH))
}

fn native_cpu_os(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::from(std::env::consts::OS))
}

fn native_cpu_page_size(_vm: &mut Vm, _args: &[Value]) -> Result<Value, VmError> {
    Ok(Value::Int(4096))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_map_key_conversions() {
        assert_eq!(MapKey::from_value(&Value::Int(7)), Ok(MapKey::Int(7)));
        assert_eq!(
            MapKey::from_value(&Value::from("aurora")),
            Ok(MapKey::String("aurora".into()))
        );
        assert!(MapKey::from_value(&Value::Float(1.5)).is_err());
    }

    #[test]
    fn test_value_display_is_deterministic() {
        let map = Value::Map(Rc::new(RefCell::new(HashMap::from([
            (MapKey::String("b".into()), Value::Int(2)),
            (MapKey::String("a".into()), Value::Int(1)),
        ]))));
        assert_eq!(map.to_string(), "{a: 1, b: 2}");
    }
}
