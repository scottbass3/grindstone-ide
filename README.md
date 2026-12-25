# Grindstone IDE

An IDE for developing Minecraft modpacks, alone or as a team: mods, configs, datapacks and KubeJS scripts in one place, versioned with git and tried in the game with one button.

It supports NeoForge and Fabric from Minecraft 1.21 onwards. This is an early version: see [what has not been tried yet](docs/design.md#step-1-results-december-2026).

## What it does

- **Import** a Prism, CurseForge or Modrinth App instance, or a plain folder. The instance is only read: the project is a copy.
- **Edit** configs and scripts, with errors and completion for KubeJS generated from the mods of the pack.
- **Manage mods**: search on Modrinth and CurseForge, add, update, disable, remove.
- **Launch** the pack in its own test instance, follow the console, and see which mods a crash involves.
- **Choose** what to keep from the files the game changed.
- **Share**: save versions, get those of the team, settle conflicts. A teammate gets the same pack from the address of the repository.

## Building

You need [Rust](https://rustup.rs), `git`, and [Prism Launcher](https://prismlauncher.org) with your Minecraft account. On Linux, GPUI also needs the development files of Wayland, XCB, xkbcommon and Vulkan.

```bash
cargo run --release -p grindstone-ide
```

The same features exist on the command line:

```bash
cargo run --release -p grindstone-cli -- --help
```

Mods that are only on CurseForge need your own API key, from [console.curseforge.com](https://console.curseforge.com). It is kept in the keychain of your computer. Without a key, Grindstone lists the files to download by hand.

## A project

| Path | Content |
|---|---|
| `pack.toml` | Name, versions and mods of the pack |
| `pack.lock` | Exact file of each mod, with its hashes and where to download it |
| `rules.toml` | Files that never belong to the project |
| `content/` | Configs, scripts, datapacks and other files of the pack |
| `.ide/` | State of this computer, not shared |

Mod files are not in the project. They are stored once per computer, outside of it.

## Code

| Folder | Content |
|---|---|
| [`crates/engine`](crates/engine) | Everything the IDE can do, without an interface |
| [`crates/kube-types`](crates/kube-types) | KubeJS types read from the jars |
| [`crates/cli`](crates/cli) | The `grindstone` command |
| [`crates/app`](crates/app) | The application |
| [`prototypes`](prototypes) | Throwaway experiments made before the first version |

The reasons behind these choices are in the [design document](docs/design.md).

To use the interface from a script, for example to test it:

```bash
echo 'find role:button' | GPUI_KIT_DRIVER=stdin cargo run -p grindstone-ide --features driver
```

`GRINDSTONE_HOME` moves the data of the application, and `GRINDSTONE_OFFLINE_NAME` launches the game without an account.

## License

[GPL-3.0-or-later](LICENSE).
