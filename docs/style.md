# Aurora Style Guide (v2)

`aurora fmt` enforces this guide mechanically. When in doubt, run the
formatter; do not hand-align code.

## Files

- UTF-8, LF line endings, one trailing newline.
- One blank line between top-level items.
- No trailing whitespace.
- Maximum recommended line length: 100 columns.

## Naming

| Kind              | Case                 | Example            |
|-------------------|----------------------|--------------------|
| Function          | `snake_case`         | `read_line`        |
| Binding           | `snake_case`         | `total_count`      |
| Type / protocol   | `PascalCase`         | `Buffer`, `Drawable` |
| Enum variant      | `PascalCase`         | `Circle`           |
| Constant          | `SCREAMING_SNAKE`    | `MAX_SIZE`         |
| Type parameter    | short `PascalCase`   | `T`, `Key`, `Value` |

## Indentation

- 4 spaces per level. Tabs are forbidden.
- Braces stay on the line that opens them.
- Closing braces align with the construct that opened them.

```au
def classify(n: i64) -> string {
    if n < 0 {
        "negative"
    } else if n == 0 {
        "zero"
    } else {
        "positive"
    }
}
```

## Spacing

- One space around binary operators: `a + b`, `x == y`, `value |> render`.
- No space after unary operators: `-x`, `!ready`, `ref value`.
- No space before `,` or `:`; one space after.
- Named arguments: `Point(x: 1, y: 2)`.
- Type annotations: `name: Type`.
- No space inside parentheses or brackets: `f(a, b)`, `items[0]`.
- Space inside braces for single-line blocks: `{ x + 1 }`.

## Statements

- One statement per line.
- No semicolons.
- Use `let` unless the value must change, then use `var`.
- Prefer expression blocks over temporary mutable variables.

## Functions

- Omit `-> unit`.
- Prefer implicit return for the final expression.
- Use `return` only for early exits.
- Keep parameter lists readable; wrap one parameter per line when they exceed
  the line limit, with a trailing comma.

## Data types

- Struct fields and enum variants: one per line, no trailing comma.
- Construct with named arguments.
- Keep variant payloads small; prefer structs for many fields.

## Low-level code

- Keep `raw { }` blocks as small as possible.
- Every `raw` block should have a comment explaining the invariant it relies on.
- Prefer `mem.alloc<T>(n)` over raw arithmetic.
- Name pointer types explicitly: `Ptr<T>` for read-only, `MutPtr<T>` otherwise.

## Comments

- `//` for explanations, `///` for API documentation.
- Explain *why*, not *what*.
- Avoid commented-out code.

## Formatting checklist

1. No semicolons.
2. No `fn`, `trait`, `impl`, `unsafe`, `let mut`, `*const`, `*mut`, `&value`.
3. Dots for member access and enum variants.
4. Constructor calls use named arguments.
5. Blocks that produce values end with an expression.
