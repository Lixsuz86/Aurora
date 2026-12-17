# Aurora for AI Agents

This is a compact rule sheet for generating and editing Aurora v2 code. Follow
it literally; the grammar is intentionally small and has no competing spellings.

## Golden rules

1. Functions start with `def`, never `fn`.
2. Immutable binding: `let`. Mutable binding: `var`. Never `let mut` or `mut`.
3. No semicolons. A newline ends a statement.
4. Blocks are expressions. The last expression is the value. Use `return` only
   for early exit.
5. Struct and enum construction uses call syntax:
   `Point(x: 1, y: 2)`, `Shape.Circle(2.0)`, `Shape.Rect(width: 3, height: 5)`.
6. `{}` is always a block, never a struct literal.
7. Member access, enum variants, and module paths use a single dot: `p.x`,
   `Shape.Circle`, `std.io.println`.
8. `::` is only for explicit generics: `identity::<i64>(1)`.
9. Interfaces: `protocol` (replaces `trait`) and
   `extend Type: Protocol { ... }` (replaces `impl`).
10. Raw code is wrapped in `raw { ... }`. Never write `unsafe`.
11. Pointer types are `Ptr<T>` and `MutPtr<T>`. Never write `*const T` or
    `*mut T`.
12. Address-of is `ref place` (and `ref mut place`). `&` is bitwise-and only.
    `*` is multiplication only.
13. Dereference with indexing: `p[0]`, `p[i]`. Never `*p` or `p.offset(i)`.
14. `nil` is the empty value for optionals and pointers. Propagate with `?`,
    default with `??`.
15. Continue a statement on the next line only when the next line starts with
    `.` or `|>`, or the newline is inside `(...)` or `[...]`.

## Templates

### Function

```au
def name(param: Type, other: Type) -> Return {
    // ...
    value
}
```

### Struct + constructor

```au
struct Point {
    x: i64
    y: i64
}

let p = Point(x: 1, y: 2)
```

### Enum + match

```au
enum Result {
    Ok(value: i64)
    Err(message: string)
}

let text = match result {
    Result.Ok(value) => "ok"
    Result.Err(message) => message
}
```

### Protocol

```au
protocol Render {
    def render(self) -> string
}

extend Widget: Render {
    def render(self) -> string {
        self.label
    }
}
```

### Raw memory

```au
let ptr = mem.alloc<i64>(8)
raw {
    ptr[0] = 1
    let first = ptr[0]
    mem.free(ptr)
}
```

## Common mistakes to avoid

| Wrong                          | Right                          |
|--------------------------------|--------------------------------|
| `fn add(a: i64) -> i64`        | `def add(a: i64) -> i64`       |
| `let mut x = 0`                | `var x = 0`                    |
| `trait Drawable`               | `protocol Drawable`            |
| `impl Drawable for Circle`     | `extend Circle: Drawable`      |
| `unsafe { ... }`               | `raw { ... }`                  |
| `*const i64`, `*mut i64`       | `Ptr<i64>`, `MutPtr<i64>`      |
| `&value`, `&mut value`         | `ref value`, `ref mut value`   |
| `*ptr`, `ptr.offset(1)`        | `ptr[0]`, `ptr[1]`             |
| `Point { x: 1 }`               | `Point(x: 1)`                  |
| `Shape::Circle(2.0)`           | `Shape.Circle(2.0)`            |
| `a; b;`                        | `a` newline `b`                |
| `x == nil` for options         | `x ?? default`                 |

## Editing checklist

Before returning code, verify:

- [ ] No `fn`, `mut`, `trait`, `impl`, `unsafe`, `::` (except generics),
      `*const`, `*mut`, or `;`.
- [ ] Every `{}` after a type name is a block, not a constructor.
- [ ] Constructor calls use `name: value` for every field.
- [ ] Enum variants are written with `.` in both construction and patterns.
- [ ] Raw operations are inside `raw { }`.
- [ ] The last expression of a value-producing block is the value.
