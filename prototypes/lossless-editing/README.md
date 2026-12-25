# Prototype 4: editing configs without losing anything

A throwaway library that changes, adds and removes keys in TOML, JSON and JSON5 files while keeping comments, order and spacing, with a command that checks it on real configs. Results are in the [design document](../../docs/design.md#prototype-4-results-december-2026). This code is not meant to become the application.

## Try it

Requires Rust and a folder of configs, which is only read.

```bash
cargo run --release -- <config folder>
cargo run --release -- <config folder> --crlf
```

For up to 25 keys spread over each file, the command changes the value, removes the key and adds it back, in memory. After each step it reads the text with a parser the editor does not use, and compares all the values. Changing a single value must also leave every other line untouched. `--crlf` does the same with Windows line endings.

## How it works

The text is the only source of truth. A parser says where each key and value is, and an edit replaces that range of the text. Whatever is not edited cannot change, including what the parser does not understand well.

- **Change**: the value only. Quotes keep their style in JSON5.
- **Add**: after the last key of the object or table, with its indentation, line ending and trailing comma.
- **Remove**: also the comments just above, up to a blank line, and the one at the end of the line.

## Code

| File | Role |
|---|---|
| `src/json5.rs` | JSON and JSON5, with its own parser |
| `src/toml.rs` | TOML, with the positions given by `toml_edit` |
| `src/comments.rs` | Which comments go with a removed key |
| `src/main.rs` | Check on a folder |

## Known gaps

- A TOML key cannot be added to a table that has no `[section]` of its own, or that is written with dotted keys.
- List items can be changed but not added or removed one by one.
- A comment that introduces a group of keys leaves with the first one if no blank line separates them.
- Each edit parses the file again.
