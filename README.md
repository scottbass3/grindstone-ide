# Grindstone IDE

An IDE for developing Minecraft modpacks, alone or as a team: mods, configs, datapacks and KubeJS scripts in one place, versioned with git and tried in the game with one button.

It is made for NeoForge and Fabric from Minecraft 1.21 onwards, and accepts Quilt, Forge and earlier versions. This is an early version: see [what has not been tried yet](docs/design.md#step-4-results-december-2026).

## What it does

- **Import** a Prism, CurseForge or Modrinth App instance, a plain folder, or an archive. The instance is only read: the project is a copy.
- **Edit** configs and scripts, with errors and completion for KubeJS generated from the mods of the pack.
- **Manage mods**: search on Modrinth and CurseForge, or give the address of a GitHub release. Add, update, disable, remove.
- **Launch** the pack in its own test instance, follow the console, and see which mods a crash involves.
- **Change it while it runs**: saved files reach the instance at once, and KubeJS reads server scripts again by itself.
- **Search** files, mods, items, recipes and text together. The page of an item tells which mod adds it, what makes it, what uses it, and where your files name it.
- **Find the culprit** of a crash or a bug: the game is launched with fewer and fewer mods, in a throwaway instance.
- **Sort the configs**: those you customized, those that are exactly what the mods write, and those left by a mod that is gone.
- **Choose** what to keep from the files the game changed, and never see again the values it changes on its own.
- **Work with git**: stage, commit, push and pull without leaving the window, and read what changed in plain words. When two people change the same mod, choose mod by mod. When you change the same lines of a script, merge them in three panes.
- **Try a branch** in another window, with its own instance.
- **Leave notes** on a mod or a file, for you and the team.
- **Make variants** for a platform or a public: they only keep their differences and follow the pack for the rest.
- **Prepare a version**: which mods a server needs, which files you may distribute and why, and what changed since the last version, for you to review.
- **Build and publish** archives for Modrinth, CurseForge and GitHub Releases, and a server pack. Nothing is sent without your confirmation.
- **Update a server**, on this computer or through SSH: only what changed is sent, and worlds are left alone.
- **Move to another version** of Minecraft or another loader, after seeing which mods exist there.
- **Add plugins**: checks, commands, forms and ways to send the pack, with the permissions that you allow. [Write your own](docs/plugins.md).

## Building

You need [Rust](https://rustup.rs), `git`, and [Prism Launcher](https://prismlauncher.org) with your Minecraft account. On Linux, GPUI also needs the development files of Wayland, XCB, xkbcommon and Vulkan.

```bash
cargo run --release -p grindstone-ide
```

The same features exist on the command line:

```bash
cargo run --release -p grindstone-cli -- --help
```

Grindstone can also install and start the game without Prism Launcher. This needs an application accepted by Microsoft and Mojang, which it [does not have yet](docs/platform-access.md).

Mods that are only on CurseForge need your own API key, from [console.curseforge.com](https://console.curseforge.com). It is kept in the keychain of your computer. Without a key, Grindstone lists the files to download by hand.

`grindstone ci-template` adds a GitHub workflow that checks the pack and builds its archives each time the team shares something. This template is under [CC0](https://creativecommons.org/publicdomain/zero/1.0/).

## A project

| Path | Content |
|---|---|
| `pack.toml` | Name, versions and mods of the pack |
| `pack.lock` | Exact file of each mod, with its hashes and where to download it |
| `rules.toml` | Files and values that never belong to the project |
| `content/` | Configs, scripts, datapacks and other files of the pack |
| `variants/` | What each variant changes in the pack |
| `changelogs/` | What changed in each published version |
| `.ide/` | State of this computer, not shared |

Mod files are not in the project. They are stored once per computer, outside of it.

## Code

| Folder | Content |
|---|---|
| [`crates/engine`](crates/engine) | Everything the IDE can do, without an interface |
| [`crates/kube-types`](crates/kube-types) | KubeJS types read from the jars |
| [`crates/cli`](crates/cli) | The `grindstone` command |
| [`crates/app`](crates/app) | The application |
| [`examples/plugins`](examples/plugins) | Plugins to start from |

The reasons behind these choices are in the [design document](docs/design.md).

To use the interface from a script, for example to test it:

```bash
echo 'find role:button' | GPUI_KIT_DRIVER=stdin cargo run -p grindstone-ide --features driver
```

`GRINDSTONE_HOME` moves the data of the application, and `GRINDSTONE_OFFLINE_NAME` launches the game without an account.

## License

[GPL-3.0-or-later](LICENSE).
