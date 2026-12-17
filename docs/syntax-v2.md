# Aurora Syntax v2

This document is the normative description of Aurora's surface syntax starting
with language version `0.2`. The goals are:

1. **One grammar, two power levels.** Safe, high-level code and raw,
   systems-level code use the same shapes. Low-level code is marked with
   explicit, local markers (`raw`, `Ptr<T>`) instead of a second dialect.
2. **Learnable by humans and AI agents.** Keywords are short, common and
   unambiguous. There is exactly one way to spell each construct.
3. **Predictable line structure.** A newline ends a statement. There is no
   semicolon and no layout ambiguity.

The old syntax (`fn`, `let mut`, `trait`, `impl`, `unsafe`, `*const T`,
`&value`, struct literals with `{}`, `::` value paths, semicolons) is removed
in 0.2. Use `aurora migrate <path>` to rewrite existing sources.

---

## 1. Lexical structure

- Source is UTF-8.
- `//` starts a line comment, `/* ... */` a nestable block comment.
- Identifiers: `[A-Za-z_][A-Za-z0-9_]*`.
- Type names are `PascalCase`; values and functions are `snake_case`;
  constants are `SCREAMING_SNAKE_CASE`.
- Newlines are significant (see §3). Consecutive newlines collapse.
- Spaces and tabs are insignificant except inside string and char literals.

### Literals

```au
42          1_000_000      0xFF       0b1010       0o755
3.14        1.5e-3         42i64      3.14f32
"hello"     r"raw \ string"     'a'     true    false    nil
```

`nil` is the single empty value. It is used for optional values and for null
pointers.

---

## 2. Bindings

```au
let name = "Aurora"      // immutable
var count = 0            // mutable

let total: i64 = 10
var buffer: [u8] = []
```

- `let` introduces an immutable binding. Assignment to it is an error.
- `var` introduces a mutable binding.
- `let mut` and a standalone `mut` do not exist.
- A type annotation is optional when the initializer determines the type.
- Uninitialized bindings require an annotation and default to `nil`.

---

## 3. Statements and blocks

A newline ends a statement. Semicolons are not part of the grammar.

A statement continues on the next line when the next line starts with `.` or
`|>`, or when the newline appears inside `(...)` or `[...]`.

```au
let doubled = numbers
    .map(|x| x * 2)
    .filter(|x| x > 10)

let result = value
    |> normalize
    |> render
```

A block is `{ ... }`. Blocks are expressions and produce a value: the value of
their last expression. Earlier statements are executed for effect.

```au
let label = {
    let base = 10
    if base > 5 { "large" } else { "small" }
}
```

`return` is only for early exit from a function. The final expression is the
implicit return value.

```au
def abs(x: i64) -> i64 {
    if x < 0 { return -x }
    x
}
```

---

## 4. Functions

```au
def add(a: i64, b: i64) -> i64 {
    a + b
}

pub def greet(name: string) {
    println("Hello,", name)
}
```

- `def` replaces `fn`.
- Parameters use `name: Type` and are comma separated. A trailing comma is
  allowed.
- `-> Type` declares the return type. Omit it for `unit`.
- Function types use the same spelling: `def(i64, i64) -> i64`.
- There is no `unsafe fn`. Raw operations are written in a `raw { }` block
  (see §9).

---

## 5. Structs and constructors

```au
struct Point {
    x: i64
    y: i64
}

let p = Point(x: 1, y: 2)
```

- Struct fields are written one per line: `name: Type`. Commas are optional
  and discouraged.
- Construction uses call syntax with named arguments. The `Point { x: 1 }`
  literal form is gone: `{}` always means a block.
- Fields are accessed with a single dot: `p.x`.

---

## 6. Enums and pattern matching

```au
enum Shape {
    Empty
    Circle(f64)
    Rect(width: i64, height: i64)
}

let a = Shape.Circle(2.0)
let b = Shape.Rect(width: 3, height: 5)

let area = match a {
    Shape.Empty => 0.0
    Shape.Circle(radius) => radius * radius * 3.14159
    Shape.Rect(width, height) => (width * height) as f64
}
```

- Variants are separated by newlines.
- The separator before a variant is a single dot, never `::`.
- Tuple variants take positional arguments; struct variants take named
  arguments.
- Match arms use `pattern => expression` or `pattern => { block }`.
- Patterns use the same spelling as construction:
  `Shape.Circle(r)`, `Shape.Rect(width, height)`.
- `_` matches anything; `x` binds; `a | b` matches alternatives.
- Guards: `Shape.Circle(r) if r > 10.0 => ...`.

---

## 7. Interfaces: `protocol` and `extend`

```au
protocol Drawable {
    def draw(self) -> string
}

struct Circle {
    radius: f64
}

extend Circle: Drawable {
    def draw(self) -> string {
        "circle"
    }
}

extend Circle {
    def area(self) -> f64 {
        3.14159 * self.radius * self.radius
    }
}
```

- `protocol` replaces `trait`.
- `extend Type: Protocol { ... }` adds a protocol implementation.
- `extend Type { ... }` adds inherent methods.
- Protocol methods are declared with `def` and no body.
- `Self` is the implementing type; `self` is the receiver.

---

## 8. Control flow

```au
if ready {
    run()
} else if waiting {
    wait()
} else {
    stop()
}

while running {
    step()
}

for item in items {
    println(item)
}

for Point(x, y) in points {
    println(x, y)
}

loop {
    break 42
}
```

- Conditions are expressions; no parentheses are required.
- `for` accepts a pattern on the left: identifier, tuple, or constructor.
- `break` may carry a value; `loop` yields it.

> Implementation status: the bytecode VM currently executes range-based `for`
> loops. Array iteration and destructured `for` patterns are parsed and type
> checked; execution support follows with the native backend.

---

## 9. Raw memory and pointers

Pointers are ordinary generic types:

| Type        | Meaning                         |
|-------------|---------------------------------|
| `Ptr<T>`    | read-only raw pointer to `T`    |
| `MutPtr<T>` | read-write raw pointer to `T`   |

There are no `*const T` / `*mut T` spellings.

### Taking an address

```au
var value = 10
let p: Ptr<i64> = ref value       // read-only view
let q: MutPtr<i64> = ref mut value // writable view
```

`ref place` is an expression. `&` is only bitwise-and and `*` is only
multiplication, so the two meanings never collide.

### Reading and writing

```au
raw {
    let first = q[0]      // dereference: q[0]
    q[0] = 42            // store through pointer
}
```

`p[0]` and `p[i]` replace `*p` and `p.offset(i)`.

### Allocation

```au
let buffer = mem.alloc::<i64>(16)   // safe: returns MutPtr<i64> or nil
raw {
    buffer[0] = 1
    mem.copy(buffer, other, 16)
    mem.fill(buffer, 0, 16)
    mem.free(buffer)
}
```

- `mem.alloc::<T>(count)` is safe.
- `mem.free`, `mem.copy`, `mem.fill`, and pointer reads/writes require
  `raw { }`.
- `raw { }` replaces `unsafe { }`. There is no `unsafe` keyword and no
  `unsafe fn`.

---

## 10. Errors and optionals

```au
def find(id: i64) -> User? {
    let user = lookup(id)?
    user
}

let name = user?.name ?? "anonymous"
```

- `T?` is `Option<T>`; `nil` is the empty value.
- `expr?` propagates `nil` from the enclosing function.
- `a ?? b` yields `b` when `a` is `nil`.
- `nil` is also the null pointer value.

---

## 11. Modules and imports

```au
use std.io
use std.collections.Map
```

- `use` paths use dots, matching value access.
- `::` survives only for explicit generic instantiation:
  `identity::<i64>(1)`.

---

## 12. Operator summary

| Precedence | Operators                          |
|------------|------------------------------------|
| lowest     | `=` `+=` `-=` `*=` `/=` `%=` ...    |
|            | `??`                               |
|            | `\|\|`                             |
|            | `&&`                               |
|            | `\|` `^` `&`                       |
|            | `==` `!=`                          |
|            | `<` `<=` `>` `>=`                  |
|            | `<<` `>>`                          |
|            | `+` `-`                            |
|            | `*` `/` `%`                        |
|            | `**` (right associative)           |
|            | `\|>` pipeline                     |
| highest    | `.` `()` `[]` `as`                 |

`&` is bitwise-and. `*` is multiplication. `|` is bitwise-or and also starts a
lambda parameter list.

---

## 13. Formatting

`aurora fmt` owns layout. The canonical form is:

- 4 spaces per level, no tabs.
- One statement per line.
- No semicolons.
- Field and variant lists one entry per line, no trailing commas unless the
  list is inline.
- A space after `:` in types and named arguments, none before.
- `else` on the same line as the closing brace of the previous branch:
  `} else {`.

See `docs/style.md` for the full guide.
