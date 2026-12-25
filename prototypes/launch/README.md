# Prototype 2: launching through Prism Launcher

A throwaway command that creates a Prism Launcher instance, launches it and follows the game from start to finish. Results are in the [design document](../../docs/design.md#prototype-2-results-december-2026). This code is not meant to become the application.

## Try it

Requires Linux, Rust, and Prism Launcher with an account. The Minecraft and NeoForge versions must have been used in Prism before.

```bash
cargo build --release
alias launch=target/release/launch-prototype

launch create <prism folder> "My test" <project folder> 1.21.1 21.1.228 3072
launch launch <prism folder> "My test" --level warn
launch follow <prism folder> "My test"
launch stop   <prism folder> "My test"
```

- `create` copies the project folder into a new instance, and never touches an existing one. The last argument is the memory, in MB.
- `launch` passes any other option on to Prism: `--world <folder>`, `--server <address>`, `--offline <name>`.
- `follow` picks up a running game, for example after the tool was closed.
- `--level` is `debug`, `info`, `warn` or `error`.

The instance calls this executable at each launch: it no longer starts if the executable is moved or deleted.

## How it works

Prism has no command to follow a game. The instance therefore declares this tool as its wrapper command, and Prism starts it in place of Java. The wrapper starts Java, copies its output and records how it ends, in `<instance>/grindstone/run`:

| File | Content |
|---|---|
| `events.jsonl` | Start with the process number, stop request, end with the exit code |
| `output.log`, `errors.log` | Output of the game, readable by the user only |

The previous run is kept in `previous-run`. Prism sends the account's token to the game through standard input, which the wrapper passes on without reading.

## Code

| File | Role |
|---|---|
| `src/prism.rs` | Instance creation and Prism command line |
| `src/wrapper.rs` | Runs between Prism and Java |
| `src/log.rs` | Output of the game turned into records |
| `src/monitor.rs` | Stages, stopping, cause of a crash |

## Known gaps

- Linux and NeoForge 1.21.1 only.
- The stages are recognized by messages of the game, which change between versions.
- Prism's own console stays hidden for the instance.
