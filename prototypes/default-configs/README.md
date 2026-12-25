# Prototype 3: default configs

A throwaway command that compares two config folders by value. It serves to measure what changes between two generations of the same configs, then what a pack's author really customized. Results are in the [design document](../../docs/design.md#prototype-3-results-december-2026). This code is not meant to become the application.

## Try it

Requires Rust, and [prototype 2](../launch) to generate the configs.

1. Prepare a project folder that contains only the pack's `mods`, and a small world in `saves` if you want the server configs.
2. Create two instances from it with `launch-prototype create`.
3. Launch each one to the main menu, stop it, and copy its `config` folder.
4. Launch them again with `--world <folder>` for the configs that need a world.

```bash
# What changes between two generations
cargo run --release -- <first config folder> <second config folder>

# What the author customized, leaving out what changes on its own
cargo run --release -- <generated config folder> <pack config folder> <second generated config folder>
```

TOML, JSON and JSON5 are compared key by key, other files as a whole.

## Code

| File | Role |
|---|---|
| `src/values.rs` | Files reduced to a flat list of values |
| `src/main.rs` | Comparison and report |

## Known gaps

- Lists are compared whole, and an item's order counts as a change (it is marked "order only").
- `.cfg`, `.snbt`, `.properties` and YAML files are not read key by key.
- Generating is done by hand, and some mods open screens that must be closed first.
