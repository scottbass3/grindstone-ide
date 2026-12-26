# Grindstone IDE: design document

> A development environment for modpack authors: edit, launch, diagnose and fix a pack in one place, then publish it to CurseForge and Modrinth.

---

## 1. Vision

### 1.1 The core loop

Developing a modpack means repeating the same cycle hundreds of times:

```
   edit ──► launch ──► observe ──► diagnose
     ▲                                │
     └───────────── fix ◄─────────────┘
```

Today this cycle is scattered across a launcher, a text editor, a file manager, raw logs and web pages. The tool brings these steps together. **A feature is a priority if it shortens this loop.** Publishing comes after, like the build and release step of a classic IDE.

### 1.2 Target users

- **The solo author**, who manages the whole pack.
- **The team**, whose members share mods, scripts, configs, quests and testing.

In both cases, some are not developers. The application keeps the look and landmarks of a classic IDE. Accessibility comes from forms, clear messages and guided actions, not from a separate simplified interface.

### 1.3 Guiding principles

1. **The project is the source, the instance is disposable.** The project lives in its own folder. The game instance is a build output that can be deleted and rebuilt.
2. **Text files in a real git repository.** No homemade versioning system.
3. **Never overwrite silently.** Any change made in game is detected and offered for review.
4. **Suggest rather than guess.** When the tool is not sure, it shows its confidence level and asks.
5. **Local first.** Editing, inspection and diagnosis work offline.

### 1.4 Out of scope

- Building another launcher for players. The IDE can start the game by itself (§11, step 4), but only for the test instances of a project.
- Developing Java mods: IntelliJ already does this.
- Hosting or redistributing mods: no mirror, no proxy.
- Managing player-side updates: the IDE produces the archive, then CurseForge, Modrinth and launchers take over.
- Compatibility with Pakku projects.

### 1.5 Supported versions

**NeoForge and Fabric, from Minecraft 1.21 onwards**, are what the IDE is made for. A project targets a single loader and a single Minecraft version.

Since step 4, NeoForge from 1.20.5, Fabric and Quilt from 1.14, and Forge from 1.12 are accepted too. The IDE tells which combinations were tried, and what is missing on the others.

Scripting tools do not cover this whole range (checked on Modrinth, December 2026):

| Tool | NeoForge | Fabric |
|---|---|---|
| **KubeJS** | 1.21, 1.21.1, 26.1.2 | **No version after 1.20.1** |
| **ProbeJS** (types for KubeJS) | 1.21.1 | No version after 1.20.1 |
| **CraftTweaker** | 1.21, 1.21.1 | 1.21, 1.21.1 |
| **Datapacks** | All | All |

Consequences:

- The IDE must not depend on KubeJS: mods, configs, datapacks, launching and diagnosis work without it.
- **1.21.1 is the reference version** for testing, on both loaders. Other versions are accepted, with scripting help available when the tool exists.
- On Fabric, recipes are changed through datapacks, or through CraftTweaker on 1.21 and 1.21.1.

---

## 2. Positioning

| Tool | Kind | What it covers |
|---|---|---|
| **Packwiz** | CLI (Go) | Git-friendly TOML files, CurseForge and Modrinth export, updates |
| **Pakku** | CLI and library (Kotlin) | CurseForge and Modrinth together, dependencies, diff, import, pack forks, CI/CD |
| **Ferium** | CLI (Rust) | Download and update from Modrinth, CurseForge and GitHub Releases |
| **pax** | CLI (Nim) | CurseForge distribution, collaboration |
| **VS Code + ProbeJS** | Editor + mod | Completion for KubeJS scripts |
| **Prism Launcher** | Launcher | Managing and launching instances |

Pakku's changelog also mentions a "Pakku Desktop" interface. Its scope remains to be studied.

**Differentiation.** Each of these tools handles part of the work: mods, scripts or launching. The IDE connects them: a crash points to the faulty mod, an unknown item ID is reported in the script, a config changed in game comes back to the project.

### Pakku limitations to overcome

- The lock file describes projects and their files, not configs. Those go through `overrides` lists that have to be declared.
- Synchronization is done by command, without live tracking.
- The client/server side starts from platform data. It can be corrected by hand, project by project.
- No store shared between projects. `fetch` does skip files that are already present and exports have their own cache, but each project downloads its own copies.

---

## 3. The IDE

### 3.1 Workspace

The layout follows IDE conventions: explorer on the left, editing tabs in the center, dockable panels at the bottom and on the sides, command palette, global search and usual shortcuts.

| Area | Content |
|---|---|
| **Explorer** | Mods, configs, scripts, datapacks, resource packs, variants |
| **Editor** | Text or form, depending on the file |
| **Problems** | Errors and warnings for the whole project, clickable |
| **Run** | Client or server launch, console, crashes |
| **Changes** | Git diff and changes coming from the game |

### 3.2 Editing

- **Configs**: text editor with syntax validation, and a form view when the structure is known. Comments and key order are preserved on save.
- **KubeJS scripts**: highlighting, errors and completion. The IDE generates the types from the pack's jars, without running the game (prototype 5, §11). An export from ProbeJS, made in the running game, can complement them.
- **CraftTweaker scripts**: highlighting at first, richer help later.
- **Datapacks and resource packs**: validation of JSON and of references (missing item, tag or recipe).
- **Specialized editors** (quests, visual recipes): later, as plugins.

### 3.3 Navigation and search

A **project index** answers questions such as:

- Which mod adds this item, and what is its display name?
- Where is this recipe defined, changed or removed?
- Which files mention this mod? What is left of it if I remove it?

It is fed by two sources:

1. **Static analysis of jars** (§5): immediate and offline, but incomplete, because some content is created by code at startup.
2. **Export from the running game**: exact, but requires a launch. It completes and corrects the static analysis.

The interface shows whether a piece of data comes from the game or from static analysis. A reference missing from static analysis alone produces a warning, not an error.

### 3.4 Running

- **Client**: launching is delegated to Prism Launcher when it is installed, because it already handles accounts, Java and libraries. The IDE can also do it alone (§11, step 4). Prism is called from the command line (`prismlauncher --launch <instance>`, with `--server <address>` or `--world <folder>` if needed). As Prism does not report what happens next, the IDE sets itself as the wrapper command of its instances: it starts Java, records the output and the exit code, and can be closed and reopened while the game runs (prototype 2, §11).
- **Dedicated server**: launched directly by the IDE, with the right Java version, once the user has accepted the Minecraft EULA.
- **Profiles**: for example "client", "server" or "client + local server".
- **Hot reload**: KubeJS server scripts and datapacks reload with `/reload`. The IDE pushes these files while the game runs and flags the ones that require a restart.

### 3.5 Diagnosis

- **Console**: live logs, filterable by level and by mod.
- **Crash analysis**: reading the report, suspect mods ranked with the clues pointing to them, links to the files involved.
- **Finding the culprit by bisection**: automatically disabling halves of the mod list, respecting dependencies, until the faulty mod or mods are isolated. Each launch happens in a throwaway instance. When the game crashes for another reason, the launch proves nothing: the search looks for a dependency that was not declared, or tries other mods.
- **Problems panel**:
  - missing or incompatible dependencies, duplicate mods;
  - invalid syntax, unknown references;
  - orphan configs of a removed mod;
  - client mod present in the server pack;
  - mod unavailable on a targeted platform.

---

## 4. Project architecture

### 4.1 Folder structure

```
my-pack/
├── pack.toml          Intent: MC version, loader, wanted mods, overrides, notes
├── profiles.toml      Shared launch profiles
├── pack.lock          Resolution: exact files, hashes, sources
├── rules.toml         Files and sections to ignore
├── content/           Shipped files: config/, kubejs/, datapacks...
├── variants/
│   ├── curseforge/    CurseForge-specific differences
│   └── modrinth/      Modrinth-specific differences
└── .ide/              Local state, ignored by git
```

Names are indicative. What matters is separating intent, resolution, content and local state.

### 4.2 Versioning: git, with no storage layer on top

Configs and scripts are text files tracked by git, which provides history, diffs, branches, restoration and collaboration.

- The **lock file does not contain configs**. It pins jars and other downloaded binaries. The git commit pins everything, configs included.
- Jars are not committed: they are retrieved thanks to the lock.
- The interface offers common operations, and the repository remains usable with any git client.
- Merging and reviewing are detailed in §7.

### 4.3 Two storages that must not be mixed

| | Project data | Jar store |
|---|---|---|
| **Content** | Configs, scripts, lock, rules | Downloaded jars, addressed by hash |
| **Location** | The project's git repository | Machine-wide folder |
| **Acceptable to lose?** | No | Yes, except files supplied by hand |
| **Into the instance** | **Copy** | **Hardlink** |

- **Why configs are copied**: the game rewrites them. With a hardlink, an in-place write would also change the source.
- **Hardlinks**: they work on Windows without administrator rights, but not across volumes. In that case: reflink if the file system allows it, otherwise copy.
- **Integrity**: a jar's hash is checked before it is materialized.
- **Cleanup**: jars that no known project references are removed first. A file supplied by hand is never deleted automatically, because it may be impossible to find again.

### 4.4 Provenance: telling the author from the game

Knowing which files the tool wrote is not enough: most configs are **generated by mods**, then changed by the author. Several signals are combined:

| Signal | What it tells |
|---|---|
| Written by the IDE | Project content |
| **Identical to the default config** | Generated, nothing to version |
| **Different from the default config** | Probably intended, to be suggested |
| **Never generated, and its mod is not installed** | Left over from a removed mod, to be suggested for deletion |
| Changed while the game is closed | Probably a human edit |
| Changed while the game is running | Ambiguous: in-game setting or automatic write |
| Matches the exclusion list (`logs/`, `saves/`, `crash-reports/`...) | Runtime state |

**Default config reference.** The IDE launches a blank instance with the mods from the lock, without the project's configs, and records the generated files. This is redone when a mod changes. Two separate generations also reveal unstable values (dates, identifiers, lists in random order), which are candidates for exclusion (prototype 3, §11).

Known limitation: some configs only appear when a world or a screen is opened. The reference therefore needs a second launch, into a small test world. Ambiguous cases go through review: include, ignore, or always ignore.

### 4.5 Ignored sections

Some keys change on every launch and must not create false changes. For each ignored key:

| Operation | Behavior |
|---|---|
| **Compare** | The key is excluded from the comparison |
| **Instance → project** | The project's value is kept |
| **Project → instance** | The instance's value is kept if it exists |
| **Export** | The project's value is shipped, or the key is omitted if the rule says so |

The project file therefore stays complete and valid, and the export does not depend on the machine. Each format needs a parser that preserves comments and formatting. TOML and JSON/JSON5 come first. An unsupported format is compared as a whole.

### 4.6 Synchronization

The IDE keeps the **last synchronized state** of each file (the base) and performs a three-way comparison:

| Project | Instance | Action |
|---|---|---|
| Changed | Unchanged | Pushed automatically to the instance |
| Unchanged | Changed | Offered in "Changes" |
| Changed | Changed | Conflict: merge by key if possible, otherwise the user chooses |

- **Game running**: pushing is put on hold, except for hot-reloadable files. The game could otherwise rewrite the config when it closes.
- **Game closed**: pending pushes are re-evaluated with the same rules.
- **Rebuilding the instance**: changes not yet brought back are reported first. Test worlds are kept by default.
- **Automatic pull from the instance**: possible file by file, never enabled by default.

> **Ordering dependency:** ignored sections (§4.5) must exist before live synchronization, otherwise every launch produces false changes.

### 4.7 Platform variants

A variant is a set of **differences applied to a common base**, not a copy of the pack:

- add, remove or replace a mod;
- replace a file, or only some keys of a config.

They are written in `variants/<name>/variant.toml`, next to the files that replace those of the pack.

The IDE shows the effective result of each variant, can launch it and checks its dependencies separately. If a key changed by a variant disappears from the base, it is reported in Problems.

---

## 5. Jar inspection

A jar is a ZIP archive: inspection is local, fast and offline. It feeds the index, diagnosis, client/server detection and pre-publication checks.

### 5.1 Metadata

- **Fabric**: `fabric.mod.json` (identity, license, `environment`, entrypoints, dependencies, incompatibilities).
- **NeoForge**: `META-INF/neoforge.mods.toml` (identity, license, dependencies and version ranges).
- **Multi-loader jars**: a single jar may contain both files. The one for the project's loader is read. A jar without metadata for that loader is reported in Problems.
- **`META-INF/MANIFEST.MF`**: the real version when the metadata contains a placeholder such as `${file.jarVersion}`.
- **Nested jars**: `META-INF/jars/` (Fabric), `META-INF/jarjar/` (NeoForge). To be walked recursively: they can satisfy a dependency and have their own license.

Formats are converted to a **common internal model**, with one parser per loader.

> **Offline mode limitation:** inspection reveals that a dependency is missing, but linking a mod ID to a CurseForge or Modrinth project requires an online request.

### 5.2 Content

- `data/<namespace>/`: recipes, tags, loot tables. Starting from 1.21 avoids handling the old folder names (`recipes`, now `recipe`). The file format may still change from one version to the next.
- `assets/<namespace>/lang/en_us.json`: display names of items and blocks.

### 5.3 Mixins

`*.mixins.json` lists **mixin classes, not their targets**. Those are read from the annotations in the `.class` files. This targeted reading is simpler and more stable than a full bytecode analysis, but depends on the names used in the jar, which differ between Fabric and NeoForge on 1.21.

Two mods targeting the same method are **often compatible**. The information mainly helps to guide crash analysis. Outside of crashes, only the riskiest cases, such as two `@Overwrite` on the same method, deserve a warning.

### 5.4 Client / server detection

| Source | Reach |
|---|---|
| User override | Authoritative, stored in `pack.toml` |
| Fabric: `environment` | Enforced by the loader |
| Fabric: client entrypoints only | A clue, not proof |
| NeoForge: `@Mod(dist = Dist.CLIENT)` | A clue: only concerns the annotated class |
| Modrinth data | Declarative, sometimes wrong. A mod "for servers" is also needed to play alone |
| What requires it | A mod needed on both sides brings what it requires on both sides |
| Test on a dedicated server | Confirms or refutes the clues |

- In `neoforge.mods.toml`, the `side` field of a dependency states where **that dependency** is required. It does not describe the side of the mod itself.
- A **server crash does not prove** that a mod is client-only: the cause may be a dependency, a config or a conflict. The IDE analyzes the crash, isolates the mod (§3.5), then **suggests** a classification.
- A successful start does not prove that the mod is useful on the server either.

The result is expressed per environment (required, optional, unsupported), with a confidence level and the clues used.

### 5.5 To avoid at first

- Extracting items and blocks through full bytecode analysis: fragile, and exporting from the game is more reliable.
- Checking jar signatures: a niche need.

---

## 6. Mod sources

### 6.1 Providers

Modrinth, CurseForge, GitHub Releases, and local files added by hand.

**Matching across platforms:**

1. By hash (SHA-1/SHA-512 for Modrinth, fingerprint for CurseForge): reliable if the files are identical.
2. Failing that, by mod ID, name and version: suggested to the user, never applied on its own. An author may publish different builds of the same version.

### 6.2 CurseForge API

- **Key, at first**: each user supplies their own. It is stored in the system keychain, never in the project, because the terms forbid sharing it. Without a key, Modrinth and local files keep working.
- **Key, later**: request a key issued for Grindstone, as Prism Launcher has ([steps](platform-access.md)). Official builds receive it at compile time, and it stays out of the repository. Users can still replace it with their own.
- **Cache**: the jar store is a **local, private** cache, like the files a launcher keeps. The tool offers no mirror, no proxy and no sharing of the store between users.
- **Distribution disabled**: if a mod's author has turned off access for third-party applications, the API does not give access to the file. The IDE opens the mod's page, the user downloads it, then the IDE imports it and checks its hash if the lock file knows it. Before that, the IDE can look for the same file on Modrinth by its hash, as Prism Launcher does.

> **To be confirmed.** Our reading is that the clause on caching targets online mirrors and proxies, not a local cache. The text does not make this distinction, however: it forbids to "save or cache any data obtained through the API or SDK" ([terms](https://support.curseforge.com/en/support/solutions/articles/9000207405-curse-forge-3rd-party-api-terms-and-conditions), read in December 2026). They also exclude products competing with CurseForge. This should be confirmed in writing when requesting the Grindstone key, along with whether a key may be embedded in an open source application. Until then, API metadata is not stored durably.

### 6.3 Importing an existing instance

This is the main entry point: start from an installed instance and get a project.

| Origin | Available information |
|---|---|
| **CurseForge** | `minecraftinstance.json`: name, version, loader, installed mods |
| **Modrinth App** | Profile folder, plus an internal SQLite database (`app.db`) |
| **Prism Launcher** | `instance.cfg`, `mmc-pack.json`, and a mod index when there is one |
| **Other folder** | Folder contents only |

The Modrinth App database is not a public format and changes often. It is read in read-only mode, as a mere complement: the import must succeed without it, even if that means asking for the version and loader.

**Steps:**

1. **Copy, never modify**: the original instance stays intact.
2. **Detect** the Minecraft version and the loader, with confirmation.
3. **Identify mods** by hash on Modrinth and CurseForge. An unknown jar becomes a local file, to be linked later.
4. **Sort files**: the exclusion list discards logs, worlds and caches. Comparing with the default configs (§4.4) separates what was customized from the rest.
5. **Have the sorting approved** on a summary screen, then create the project and its first commit.
6. **Verify**: rebuild an instance from the project and launch it.

If the instance comes from a pack published by someone else, its origin is kept and recalled before publishing: importing a pack does not grant the right to republish it.

`.mrpack` files, CurseForge archives and exported Prism instances follow the same path. A CurseForge archive only has the numbers of its mods: it needs a key.

---

## 7. Teamwork

Git provides the exchange; the IDE adapts it to modpacks. **No server of our own**: a repository on GitHub, GitLab or elsewhere is enough.

### 7.1 The same environment for everyone

- Cloning the project is enough to get the same instance: same mods, configs and launch profiles.
- Files that cannot be downloaded automatically are listed with their page and expected hash.
- Rules, profiles and notes are shared. Preferences, API keys and instance state stay personal.

### 7.2 Accessible git

- **The words of git**: stage, commit, push, pull, merge, branch. What is learned here serves everywhere else, and the documentation of git applies. An earlier version used words of its own ("save a version", "get", "share"), which had to be translated back for anyone who knew git.
- **The Changes view follows the git panel of Zed**: tracked and untracked files with a box to stage them, the commit message below, and one button that offers the next useful contact with the remote (fetch, pull, push or publish the branch). When nothing is staged, tracked files are committed.
- `pack.toml` and `pack.lock` are always staged together, because a mod is in both.
- The last commit can be undone until it is pushed.
- What the game changed stays in its own section, with its own words: it is not git's. On the command line, `push` and `pull` are git's, and `instance push` and `instance pull` are the exchanges with the game. `commit` takes the same files as the button of the view, and tells which new files it leaves out.
- **Readable summary** of changes, reused for commits, reviews and the changelog:

  > Create updated, 2 mods added, 3 recipes changed, 1 config changed

### 7.3 Merging without breaking the pack

| Content | Strategy |
|---|---|
| `pack.toml` | Merge by mod, with an explicit message: "Alice updated Create, Bob removed it" |
| `pack.lock` | Regenerated from the merge, keeping the versions already pinned |
| Known configs | Key by key merge |
| Scripts and other texts | Line by line, then in three panes when both sides changed the same lines |
| Binaries (NBT structures, textures) | Choose one of the two versions |

**The three panes follow the merge tool of IntelliJ IDEA**: ours on the left, theirs on the right, and between them the result, which can be edited.

- The result starts as the common ancestor. Each change is accepted or ignored from the side that made it, and links show where it goes.
- Changes that only one side made are applied together, from one side or both. A preference does it when the merge opens.
- The two sides of a conflict can both be accepted: the second one goes below the first.
- A simple conflict, where the two sides changed different words, is resolved on request. Numbers, versions and identifiers such as `minecraft:stone` count as one word, because half of one with half of another makes no sense.
- Undo brings back the decisions along with the text.

Not taken from IntelliJ: ignoring whitespace, and resolving conflicts with the help of the language.

A merge without git conflicts can still break the pack, for example if a dependency was removed. The IDE therefore reruns the Problems panel checks after each merge.

### 7.4 Reviewing and testing someone else's work

- **Test a branch separately**: the IDE opens it in a separate folder and instance, without touching work in progress. The shared store avoids duplicating jars.
- **Compare two versions** of the pack: mods, configs, scripts and recipes.
- **Warn early**: report that an open file has also been changed on another remote branch.

### 7.5 Remembering decisions

A note can be attached to a mod or a config, for example "pinned to 1.4, 1.5 breaks quests". It is versioned and shows up when someone attempts the change.

### 7.6 Automation

The engine can also be used from the command line (§10.3). CI can then check the pack, start a test server and build the archives on every proposed change.

The CurseForge key raises a question there: it is personal and must not be shared. Use in CI is to be included in the confirmation request (§6.2).

### 7.7 Not planned

Real-time collaborative editing, which would require a server and adds little as long as everyone tests in their own instance.

---

## 8. Publishing

### 8.1 Steps

1. **Check**: Problems panel, dependencies of each variant, distribution rights.
2. **Test**: starting the client and the dedicated server.
3. **Build**: `.mrpack`, CurseForge archive, server pack.
4. **Write**: changelog generated from the differences between two versions, then reviewed.
5. **Publish**: upload to the platforms after confirmation.

### 8.2 Checking distribution rights

Every file of every variant is checked:

| Situation | Modrinth | CurseForge |
|---|---|---|
| File present on the platform | Referenced | Referenced in the manifest |
| File absent from the platform | License allowing redistribution, or author's permission with proof | Only if the mod is on the approved list |
| Author's personal permission | Accepted with proof | Not accepted |

- **Modrinth**: the presence of the *project* is not enough, the **exact file** must be there ([rules](https://support.modrinth.com/en/articles/8797527-obtaining-modpack-permissions)). URLs in a `.mrpack` are limited to a few domains ([format](https://support.modrinth.com/en/articles/8802351-modrinth-modpack-format-mrpack)).
- **CurseForge**: an external mod must be on the list of approved mods ([rules](https://support.curseforge.com/en/support/solutions/articles/9000197908-exporting-custom-modpacks)). The distribution setting seen in §6.2 is a separate matter: it governs access by third-party applications.

The result is "compliant", "to be checked" or "blocking", with its justification. Since license fields are unreliable, the user can correct the result and attach proof. **The tool helps prepare a publication, it does not give legal advice.**

---

## 9. Extensibility

The core defines internal interfaces from the start: config formats, mod providers, editing views, problem analyzers, deployment targets.

The **public plugin API** came in step 4, once these interfaces had been proven by built-in features. A plugin is written in JavaScript and adds commands, checks, forms for a config file, and ways to send the pack. It runs third-party code: it declares its permissions, and does nothing before the user allows them. See [the guide](plugins.md).

Next candidates: deployment to a hosting provider, quest editor. The second needs views richer than a form.

---

## 10. Technical choices

### 10.1 Foundation: Rust, GPUI and gpui-kit

The application is written entirely in Rust.

- **GPUI** is the interface framework created for the Zed editor (Apache-2.0).
- **gpui-kit** is a component library built on top of it (Apache-2.0). It comes from **Longbridge**, not from the Zed team. Zed has its own components, under the GPL.

Division of work, as found in the code in December 2026:

| Need | Solution | Left to do |
|---|---|---|
| Windows, dockable panels, tabs, tree, command palette, forms | gpui-kit | Assembly |
| Code editor, highlighting, find in file | gpui-kit (Tree-sitter) | Missing grammars: JSON5, ZenScript |
| Completion, hover, rename, diagnostics | Display in gpui-kit | **LSP client**: start the server and connect the two. About 400 lines in the prototype, with `lsp-types` |
| Diff display, unified or side by side | gpui-kit | Computing pack-specific differences |
| Git conflicts in three panes | Our own, on the editor of gpui-kit | Merging by key and by mod (§7.3) |
| Git operations | `git` executable | Interface: changes, commit, branches, history |
| Lossless editing of TOML, JSON and JSON5 | `toml_edit`, for the positions in TOML files | Editing by text ranges, and the JSON5 parser. About 700 lines in prototype 4 |
| Log console | gpui-kit virtual lists | Filters and links to files |
| Project-wide search, Problems panel, launch profiles | — | To be written |

gpui-kit's `tig` example, a small read-only git history browser, is a good starting point.

**Why the `git` executable**: it honors the user's configuration, credentials and hooks. On the other hand, its presence must be checked, and its installation guided if it is missing.

**JavaScript**: KubeJS completion requires a TypeScript language server. The one in TypeScript 7 is a native binary that runs without Node.js (verified in prototype 1). Its memory use needs watching on large packs (§11).

Sources: [GPUI](https://github.com/zed-industries/gpui), [gpui-kit](https://github.com/longbridge/gpui-kit), [Zed](https://github.com/zed-industries/zed).

### 10.2 What can be reused from Zed

Since the IDE is under GPL-3.0-or-later (§10.4), Zed's license is no longer an obstacle. Coupling still is:

- **License**: almost all of its modules are under GPL-3.0-or-later, including git, diff, editor, terminal and search. Their code can be copied or adapted, keeping the copyright notices and stating the changes.
- **Coupling**: modules depend heavily on one another, and on interface components that differ from gpui-kit's.

| Zed module | Lines of Rust | Internal modules pulled in | Reuse |
|---|---|---|---|
| `git_ui` | 54,000 | 106 | Unrealistic, use as inspiration |
| `editor` | 195,000 | 91 | Unrealistic, gpui-kit has its own |
| `terminal_view` | 12,000 | 92 | Unrealistic; `alacritty_terminal` (Apache-2.0) if needed |
| `git` | 11,000 | 13 | Possible |
| `lsp` | 3,000 | 5 | Possible, to be compared with `async-lsp` |

**Rule:**

1. gpui-kit and existing libraries first.
2. Zed as a **design reference**: ergonomics, structure, edge cases.
3. Reuse a small module or an excerpt when it saves time without pulling in the rest of Zed. Its origin is noted in the code. To be avoided until the question of proprietary plugins (§13) is settled.

### 10.3 An engine separate from the interface

Project, lock, store, jar inspection, synchronization and builds live in a **Rust library that does not depend on GPUI**. The application and the command line use the same one.

- A team's CI applies exactly the same logic as the IDE.
- The engine can be tested without an interface.
- Changes in GPUI only affect the display layer.

### 10.4 License

The IDE, its engine and its command line are under **GPL-3.0-or-later**. Any modified version that is distributed must remain free, which prevents a platform from shipping a closed version.

- **Accepted limitation**: an online service based on a modified version of the engine would not have to publish its code. That is what the AGPL would have covered.
- **Packs created with the IDE**: they are not subject to its license. File templates copied into a pack are under a very permissive license (CC0, for example) to remove any ambiguity.
- **Possible companion mod**: a separate project under a permissive license, because it is loaded alongside Minecraft's proprietary code.
- **Dependencies**: their license must be compatible with the GPL-3.0, which is the case for GPUI and gpui-kit (Apache-2.0).
- **Name and logo**: to be protected separately, the code license does not cover them.

### 10.5 Other choices

| Topic | Choice |
|---|---|
| **Pakku** | Independent tool, no compatibility planned |
| **Launching** | Prism Launcher first, for its command-line interface. It also handles the Microsoft account and game installation. The IDE can do both itself since step 4 |
| **Plugins** | JavaScript, in QuickJS (MIT) through rquickjs (MIT) |
| **GPUI and gpui-kit versions** | Pinned, upgraded deliberately and together |

---

## 11. Roadmap

### Step 0: clear the risks

Five throwaway prototypes, since removed from the sources. The links below lead to the last version that had them:

1. **Interface**: a mini IDE with GPUI and gpui-kit. Open a pack, edit a KubeJS script with ProbeJS types through a language server, show a diff and resolve a conflict. To be tested on Linux and Windows, with Minecraft running alongside.
2. **Launching**: create a Prism instance, launch it and follow its logs from the tool.
3. **Default configs**: generate them twice on a large pack and measure what varies.
4. **Lossless editing**: change a real TOML and a real JSON5 file while keeping comments and formatting.
5. **Static types**: generate the KubeJS types from the jars, without running the game.

#### Prototype 1 results (December 2026)

Code in [`prototypes/interface`](https://github.com/scottbass3/grindstone-ide/tree/224f6eee61a22bba03df1183854af44d29dc5735/prototypes/interface), tried on Linux with Breizh Craft S2 (NeoForge 1.21.1, 422 mods). **GPUI and gpui-kit fit the project**, subject to the remaining tests below.

| Checked | Result |
|---|---|
| Opening the pack | File tree available in 0.2 s |
| KubeJS completion, hover, syntax errors | Work, with example types written by hand |
| Git diff and conflict | Work all the way to saving the merge |
| Memory in normal use | 134 MB for the application, 31 MB for the TypeScript server |
| CPU when idle | 0% |

What to plan for:

- **TypeScript server memory**: 0.7 to 1.3 GB with 12,000 classes and 25,000 fake identifiers. Completion then takes 0.2 s, and 1 s the first time. It must therefore be possible to stop the server while the game runs.
- **Very long lines**: `minecraftinstance.json` is a single 2.2 MB line, and each keystroke in it takes 0.6 s. Such generated files should be opened read-only or reformatted. A 290 KB JSON file of 10,700 lines stays smooth.
- **Type errors**: the pack's `jsconfig.json` files contain `checkJs: false`. Only syntax errors are therefore reported; a badly written recipe is not. Solved in step 1.
- **Lenient JSON**: three of the pack's configs contain comments in a `.json` file. Validation must give a warning, not an error.
- **"Accept Both"** can produce a script that makes no sense, which confirms the value of pack-aware merging (§7.3).

Still to be tried: Windows, Minecraft running alongside, and dockable panels.

#### Prototype 2 results (December 2026)

Code in [`prototypes/launch`](https://github.com/scottbass3/grindstone-ide/tree/224f6eee61a22bba03df1183854af44d29dc5735/prototypes/launch), tried on Linux with Prism Launcher 11.1.1, NeoForge 1.21.1 and a small pack (KubeJS, Rhino and Create). **The IDE can create an instance, launch it and follow it to the end through Prism.**

| Checked | Result |
|---|---|
| Creating an instance | Recognized by Prism, whether it is open or not |
| From the request to the main menu | 25 to 32 s, including 3 to 7 s before Java starts |
| Opening a world directly | Works with `--world` |
| Error in a KubeJS script | Shown with its file and line |
| Missing mod dependency | Detected, although the game stays open on an error screen |
| Mod that crashes at startup | Detected, with the cause |
| Stopping from the tool | 0.4 to 1 s, world saved |
| Tool closed during play | The game continues and the tool picks it up again, with the full log |
| Prism killed during play | The game and its log continue |

What to plan for:

- **Prism's exit code is not enough**: when Prism is already open, the command returns at once, without saying whether the game started. The wrapper is what makes the follow-up reliable.
- **The wrapper must stay in place**: Prism refuses to launch the instance if the executable is missing. The IDE must keep it at a stable path, and remove it from the instances when it is uninstalled.
- **Every component must be listed**, including LWJGL: Prism checks dependencies at launch but does not add them. The game then stops with an unclear Java error.
- **"Ready" does not mean "working"**: with broken mods, the log goes through the same stages as a normal start.
- **A healthy start already logs errors**, 3 in the test: narrator, Realms, offline account. The console needs a list of harmless messages, otherwise they hide the real ones.
- **A forced stop looks like a crash** if the request is not recorded: Java returns code 143.
- **The first crash report is the one to read**: broken mods often cause a second crash that points to another mod.
- **Some mods start their own process**: Crash Assistant takes a stop requested by the tool for a crash, opens its window and keeps running after the game.
- **First launch of a version**: the prototype relies on version metadata that Prism has already downloaded. The IDE must fetch it, or have Prism do so.

Still to be tried: Windows, where the wrapper and stopping work differently, a signed-in account (the tests ran offline), Fabric, a crash during play and a crash of Java itself. Prototype 3 then used the same code on a pack of 410 mods.

#### Prototype 3 results (December 2026)

Code in [`prototypes/default-configs`](https://github.com/scottbass3/grindstone-ide/tree/224f6eee61a22bba03df1183854af44d29dc5735/prototypes/default-configs), tried on Linux with the 410 jars of Breizh Craft S2 and none of its configs. Two separate instances were each launched twice: to the main menu, then into a small world. **Default configs are stable enough to serve as a reference.**

| Checked | Result |
|---|---|
| Time per launch | About 2 min to the main menu, with 8 GB of memory for the game |
| Files generated | 668 at the main menu, 865 after opening a world |
| Identical files between the two instances | 846 out of 865 |
| Values that differ | 9 out of 16,936 in TOML and JSON files, 3 of them only by the order of a list |
| Values changed by the second launch | 5 |

The pack's 1,072 config files, compared with this reference:

| Files | Meaning |
|---|---|
| 799 | Same values as the default, or changes on its own: nothing to version |
| 61 | Customized. In TOML and JSON, 96 values out of 19,829, 24 of which are only version numbers |
| 140 | Belong to mods that are no longer installed |
| 39 | `.bak` backups made by the game |
| 33 | Written by the author (quests, default options, images) or created during play |

What to plan for:

- **Compare values, not text**: list order, comments and dates in comments change without any meaning.
- **A generation can crash at random**: one launch out of five failed, because two mods changed the same table at the same time. The IDE must try again, in a new instance.
- **Some mods wait for a click**: a welcome screen, then a warning about the test world (WorldWeaver and BCLib), blocked the automatic opening of the world. A list of known screens is needed, with the setting that turns each one off, and a clear message for the others.
- **Take the reference after the second launch**: a few mods complete or migrate their own config at that point.
- **Machine-dependent values** do not show up here, because both generations ran on the same computer. `modelBakingThreadCount`, for example, probably depends on the processor.
- **Cost**: two launches of 2 min and 8 GB of memory. Generating must stay in the background, on request or when mods change, and not while the game runs.

Still to be tried: another computer, Windows, Fabric, and configs that depend on the pack's KubeJS scripts.

#### Prototype 4 results (December 2026)

Code in [`prototypes/lossless-editing`](https://github.com/scottbass3/grindstone-ide/tree/224f6eee61a22bba03df1183854af44d29dc5735/prototypes/lossless-editing), tried on the 911 TOML, JSON and JSON5 configs of Breizh Craft S2. **Configs can be edited without losing comments or formatting**, by replacing only the affected range of the text.

| Checked | Result |
|---|---|
| Files read | 910 out of 911 |
| Changing, removing and adding back 7,396 keys | No wrong value, according to a second parser |
| Lines touched when changing a simple value | Only the line of that value |
| Same check with Windows line endings | Same result |

What to plan for:

- **`toml_edit` alone is not enough**: it adds a line break at the end of files that have none (18 in the pack), and removing the first key also removes the comment at the top of the file. It now only gives positions.
- **Files the game accepts can be invalid**: `quark-common.toml` has a stray carriage return that strict TOML refuses. Such a file must stay editable as text, with an offer to repair it.
- **Which comment belongs to a key is a guess**: those just above it, up to a blank line. The comment that introduces a group can therefore leave with its first key.
- **Other formats**: SNBT, `.cfg`, `.properties` and YAML make up about 80 files of the pack. They are compared as a whole for now.

Still to be tried: adding items to lists, and TOML tables without a section of their own.

#### Prototype 5 results (December 2026)

Code in [`prototypes/static-types`](https://github.com/scottbass3/grindstone-ide/tree/224f6eee61a22bba03df1183854af44d29dc5735/prototypes/static-types), tried on Linux with the installed Breizh Craft S2 (410 jars in `mods`, 831 with nested ones). **Types good enough for the pack's scripts can be generated without running the game.**

| Checked | Result |
|---|---|
| Generation time | 1.4 s for the whole pack |
| Output | 2,610 classes, 126 events, 11 MB |
| TypeScript server memory | 265 to 350 MB |
| Completion among 33,285 items | 0.2 s |
| Type checking of the 13 scripts, outside strict mode | 0.3 s for the server scripts, no false error |
| Members used by the scripts that have a type | 114 out of 158; the other 44 are in 4 functions whose parameters have no type, and get one once those are annotated |
| Vanilla identifiers | All 1,333 items and 1,060 blocks, plus 2 false blocks |
| Subclasses accepted where their parent is expected | 969 out of 982 |

What to plan for:

- **One launch is still needed at installation**: NeoForge prepares the patched Minecraft classes on first launch. The IDE could run that step itself once it installs the game.
- **Unknown identifiers must be warnings, not errors**: some mods register blocks that no file in their jar describes.
- **Value conversions are written by hand** and must be checked with each KubeJS version. A conversion KubeJS declares but we do not know is typed `any`, which avoids false errors.
- **Type checking uses the IDE's own settings**: the pack's `jsconfig.json` files turn it off, and strict mode rejects the `null` that Java accepts.
- **Mistakes in the pack become visible**: `create/blaze_burner.js` uses the tag `#neoforge:dusts/glowstone`, which no jar defines. NeoForge provides `#c:dusts/glowstone`.

Not compared with a real ProbeJS export, because the installed pack does not contain ProbeJS. Still to be tried: that comparison, other packs and other KubeJS versions.

### Step 1: first usable version

NeoForge and Fabric from 1.21 onwards, with systematic testing on 1.21.1.

- Importing a CurseForge, Modrinth App or Prism instance, or a plain folder (manual sorting of configs at first)
- Git project, lock file, jar store
- Minimal git: see changes, save, get, share, resolve a conflict
- Cloning a project and rebuilding the same instance on a teammate's machine
- Adding, removing and updating mods
- Editing configs, datapacks and KubeJS scripts, with types generated from the jars
- "Launch" button, console, simple crash analysis
- Problems panel: dependencies, duplicates, syntax, wrong loader
- Project → instance push with conflict detection, manual pull from the instance

**Success criterion:** import a real instance, fix a recipe or a config, check the result in game and share the fix with a teammate, without opening another editor or a file manager.

#### Step 1 results (December 2026)

Code in [`crates`](../crates), tried on Linux with a real instance of Breizh Craft (NeoForge 1.21.1, 416 mods and packs, 1288 other files). **The success criterion is met on this pack, except for downloading the mods.** The teammate was a second copy of the application on the same computer, with a local shared repository. Its mods were copied from the first one, and three files removed on purpose were supplied from the command line.

| Checked | Result |
|---|---|
| Importing the instance | About 2 s, including the search on Modrinth: 330 files found there, 85 on CurseForge only, 1 local. The instance is untouched |
| Building the test instance | 1704 files in 3 s, mods linked from the store |
| Mistake in a recipe | Underlined in the editor, with the right name suggested |
| Fixing it while the game loads | The script reaches the instance on save, and KubeJS adds the recipe |
| Sharing | The teammate gets the same pack and launches it. KubeJS reports the shared recipe as added, with no failure; it was not crafted by hand |
| Same line changed by both | Shown as a conflict, settled in the application, then shared |
| Crash report | Simulated: names the right mod, which one click disables |
| Memory, development build | About 350 MB just after opening the project, 200 of them private. Generating the types goes up to 1.2 GB for a few seconds. TypeScript adds about 190 MB. A long session reached 1.15 GB; memory kept after generating the types is now given back, but no long session was measured since |

What it taught:

- **Type errors in scripts**: ProbeJS turns them off in the pack's `jsconfig.json`. The editor turns them back on for itself, except for missing types, which JavaScript cannot express. On the pack's scripts, no false error is left.
- **Files the game rewrites**: only 3 or 4 differences after each run, such as reload timings. Ignoring them is part of step 2.
- **Crash Assistant** and similar mods take a requested stop for a crash. The IDE closes what the game leaves behind when it stops it.
- **Leaving a world** froze the pack once, with the game's own server still running. The cause is not known; stopping from the IDE worked.

Not tried yet:

- downloading from Modrinth and CurseForge, and therefore adding or updating a mod from there. Search and the list of updates work with Modrinth; nothing that needs a CurseForge key was tried;
- Fabric, Windows and macOS. Launching relies on Linux features and has to be adapted for Windows;
- real CurseForge and Modrinth App instances, only imitated in tests. The Modrinth App database is not read: the versions come from the logs, and are confirmed by the user;
- installing TypeScript from the application, and the dialogs that choose a file or a folder;
- playing with a signed-in account: the game was launched offline.

### Step 2: fast loop

Default config reference, ignored sections, then live synchronization. Hot reload, index and navigation, finding the culprit by bisection.

For teams: readable summary of changes, pack-aware merging, testing a branch in a separate instance, notes.

#### Step 2 results (December 2026)

Tried on Linux with the same copy of Breizh Craft (NeoForge 1.21.1, 416 mods and packs), without an account. The teammate was a second copy of the project on the same computer.

| Checked | Result |
|---|---|
| Default configs | Two launches, 3 min 30 and 7 min, the second into a small test world. Of the 1044 files of the pack that could be compared, **801 are exactly what the mods write**, 71 were customized and 172 come from no mod of the pack: made by the author, or left by a mod that is gone |
| Removing the defaults | The 801 files leave the project in two clicks. The pack still starts and opens a world without them |
| Values that change on their own | 7 found by comparing the two launches, ignored in one click |
| Hot reload | With a world open, a script added to the project was read by the game 3 to 5 s later, and its recipe was active after about 10 s. A mistake in the script comes back to the list of problems, with its file and line |
| Search | Items and recipes of the 416 jars read in about 2 s. An item's page gives its mod, its recipes, its tags and the lines of the project that name it |
| Finding a culprit | A mod made to break the start was hidden among 410 others. It was found in 14 launches and 18 minutes, without a question. On the way, the search discovered that a mod needs Sodium without declaring it, and kept them together |
| Same mod changed by both | Shown mod by mod, in words, with every other change already combined. The checks run after the merge reported that a mod the teammate disabled was needed by another |
| Branch of a teammate | Compared in words, opened in another window, then brought in |
| Changes shared by a teammate | Announced in the title bar, and on the open file with their author |
| Memory, development build | About 250 MB with the project open, TypeScript aside. Nothing is used while idle |

What it taught:

- **Undeclared dependencies**: some mods use the code of another without saying so. A naive bisection would then follow the wrong crash. The missing class named by the crash now tells which mods to keep together.
- **Hidden game window**: NeoForge's loading window stops the game with a question when it is not visible, for example on another workspace. It is turned off while searching for a culprit.
- **KubeJS answers before reloading**: a request accepted says nothing about the scripts. The end of the reload and its errors are read from the console of the game.
- **Prism Launcher** forgets a launch requested while it is closing. The IDE waits for it, and asks a second time.
- **First launch screens**: without the configs of the pack, some mods ask a question before a world opens. The IDE says so, but the user has to answer.
- **Values that changed between two launches** are only suggestions: one of them was the answer to such a question.

Not tried yet:

- sharing through a real server, such as a private GitHub repository. The automatic look at the team's changes was only tried with a local one;
- finding a culprit when a world opens, or by looking in the game; and a problem caused by two real mods together, only simulated in tests;
- reloading client scripts, and generating the default configs from the application rather than from the command line;
- downloading mods, Fabric, Windows and macOS, as after step 1.

Limits:

- recipes are those of the mods, before scripts change them. Exporting them from the running game, as planned in §3.3, is not done;
- hot reload covers the server and client scripts and data of KubeJS. Assets need F3 + T, and startup scripts a new launch.

### Step 3: publishing

Client/server detection and server pack, variants, rights checking, exports, changelog, publishing. Command line and CI template for teams.

#### Step 3 results (December 2026)

Tried on Linux with the same copy of Breizh Craft. Nothing was sent to Modrinth or CurseForge: publishing was tried with a small server on the same computer that answers like them.

| Checked | Result |
|---|---|
| Client/server detection | 415 enabled files read in 1.5 s. From the jars alone, 18 mods are recognized as client-only. Once 330 files were found on Modrinth by their hash, 69 files are for the client, 346 are for both sides, and about 85 have no reliable clue |
| CurseForge archive | 407 files referenced, all with the same project and file numbers as in the original archive of the pack. 8 files are included and to be checked |
| Modrinth archive | 329 files referenced. 44 of the others are forbidden by their license: the pack cannot go to Modrinth as it is, and the IDE says why for each of them |
| Variant for Modrinth | The 44 mods left out in one command. The checks then found 4 mods that needed them. The variant takes 4 KB in the project, and has its own instance. The game reached its main menu in 3 min 12 |
| Variant changed in its own window | A value changed in a config becomes one line in `variant.toml`. The rest of the file keeps following the pack |
| Server pack | 346 mods and the files of the pack, 1 GB, without client mods nor accepted license |
| Same project, same archive | Built twice, the archives are identical byte for byte |
| Changelog | Written from the last version, then opened in the editor to be reviewed |
| Publishing | 217 MB sent to the local server with its changelog, hidden by default, after a confirmation that recalls where the pack comes from |

What it taught:

- **"Server" on Modrinth includes playing alone.** Dungeon mods are declared as not needed by the client, but removing them from the client would remove the dungeons of a solo world. They are kept on both sides.
- **Declared sides contradict each other.** A content mod required a library declared for the client only. What a mod for both sides requires is kept on both sides.
- **An entry point reserved to the client does not hurt on a server**: NeoForge does not start it. When it contradicts the platform, the mod is kept on both sides and shown as unsure.
- **Licenses are free text**: "ARR", "All Right Reserved", "MIT (code) / All Rights Reserved (assets)". Anything that is not clearly open is to be checked.

Choices made on the way:

- The **result of a variant** is a project like any other, in `.ide/variants`. It is opened, launched and exported with the same code, and what is changed there is brought back as differences.
- The **server pack does not contain the server**. Its start script downloads the mod loader and Minecraft on the server, and its operator accepts the license.
- **Tokens** to publish are kept in the keychain, or read from the environment on a build server.

Not tried yet:

- **starting the real dedicated server**, from the IDE and from the scripts of the server pack. It has to download Minecraft's server, whose license only the user can accept. The commands were compared with those of NeoForge's installer, and the trial was only simulated in tests;
- publishing on the real platforms, whose answers can differ from the documentation;
- installing the archives in the CurseForge and Modrinth applications;
- the CI template on GitHub;
- Fabric, Windows and macOS, as after the previous steps.

Limits:

- **CurseForge's list of approved mods** cannot be read automatically. The IDE links to it, and the user records what they found;
- without the CurseForge key of someone, a build server cannot get the mods that are only there, nor the files that only exist on the computer of their author. The archives that need them are left out: always the server pack, and the CurseForge archive when the pack includes local files;
- the content of resource packs, scripts and configs is not checked: only whole files with a license are;
- a mod isolated after a server crash is named, but its side is not changed without the user.

### Step 4: opening up

Other loaders and earlier versions, plugin API, deployment, GitHub Releases, archive import, loader × version compatibility matrix.

**Grindstone's own CurseForge key**, so that users no longer have to supply one (§6.2).

**Microsoft sign-in**, as an alternative to Prism Launcher: the user signs in, and the IDE downloads the game and installs versions and loaders itself.

- Mojang reviews every new application that asks for access to Minecraft accounts ([process](https://help-redesign.zendesk.com/hc/en-us/articles/38994884924941-Java-Edition-Game-Service-API-Review-or-Application-Process)). The request should be sent well before development starts.
- It also means storing sign-in tokens securely, and managing Java, libraries and loader installation.
- Game files come from Mojang's servers and are never redistributed.

#### Step 4 results (December 2026)

Tried on Linux with the same copy of Breizh Craft for NeoForge, and with packs of two or three files for the other loaders. Nobody signed in: the application is not registered yet. Signing in was tried with a small server on the same computer that answers like Microsoft and Mojang, and the game was started offline.

| Checked | Result |
|---|---|
| Launcher of the IDE, NeoForge 21.1.228 | Installed in 33 s, with the files Prism Launcher already had. The client it prepares is identical to Prism's, byte for byte. The real pack reached its main menu in 3 min 26 |
| Other loaders, on 1.21.1 | Main menu in 21 s with Fabric 0.20.1, and 29 s with Quilt 0.20.0-beta.9 |
| Forge 47.4.32, on 1.20.1 | Installed in 50 s with its downloads, Java 17 included. Main menu in 31 s |
| Default configs without Prism | Both launches on the three small packs and the real one. On the real pack, no world opened: the welcome screen of a mod was waiting for an answer, as in step 2, and the IDE says so |
| Prism Launcher | Still starts the same pack, with the choice made in the settings |
| Versions that suit the pack | Every loader and version at once, in 3.5 s. The most favorable move, to 26.1.2, keeps 188 of the 409 mods. 136 have no version there, and 85 are not known by Modrinth |
| Archive import | The Modrinth archive of the pack gives the same 415 files, by their hash, and the same configs, in 3.5 s |
| Deployment to a folder | 830 files the first time, in 2.4 s. The second time, nothing to send |
| Plugins | Two examples: a check, a command, a form and a message to Discord. The form changed a config of the real pack, and the check appeared among its problems. The message was not sent |

What it taught:

- **A mod can claim a loader it does not work with.** A NeoForge jar with a leftover description for Fabric stopped the game. The IDE named it as the suspect.
- **Loader versions cannot be sorted as text**: a beta that comes first in a list can be years older than the stable one. The IDE sorts them by their numbers.
- **Forge and NeoForge build a part of the game on each computer**, with their own tools. The IDE runs them as their installer describes, and checks the hash of what they produce.
- **A pack can write nothing**: nearly empty packs found mistakes that a pack of 400 mods had hidden.

Choices made on the way:

- **Plugins run in QuickJS**, a small JavaScript interpreter inside the engine, rather than in `gpui-shell`. They work the same on the command line, and only reach what they are given: no file outside of the pack, no program, and only the servers they declared.
- **A plugin that changes has to be allowed again.** The guide is in [plugins.md](plugins.md).
- **Prism Launcher stays the default** when it is installed. The IDE starts the game itself when someone signs in without Prism, or when it is chosen in the settings.
- **Offline play needs an account** that signed in once, as with other launchers.
- **A deployment only deletes what a former one brought.** Worlds and files of the server are left alone, and replaced configs are kept in a folder.
- **Quilt uses the mods of Fabric** when they have no version of their own.

Waiting for someone else:

- **CurseForge's key** and **Microsoft's sign-in** are written, and off in builds without them. Only the person responsible for the project can ask for them: the steps are in [platform-access.md](platform-access.md).

Not tried yet:

- signing in with a real account, and playing online with the launcher of the IDE;
- large packs on Fabric, Quilt and Forge, and any other version of the game. The IDE shows which combinations were tried;
- moving a real pack to another version, then starting it;
- importing a CurseForge archive with a real key, or an archive made by someone else;
- sending to a real server through SSH, publishing a real release on GitHub, and installing the servers of Quilt and Forge;
- Windows and macOS, as after the previous steps.

Limits:

- **Forge before its installers of 2020**, mostly on Minecraft 1.12 and older, needs Prism Launcher;
- opening a world by itself needs Minecraft 1.20. Before that, looking for the culprit of a problem that appears in a world is not possible;
- types for KubeJS come from the jars for NeoForge only. Elsewhere, they come from ProbeJS;
- moving a pack changes its mods, not its configs or scripts: they have to be reviewed;
- a plugin cannot open a page of its own, beyond a form for one file.

### Dependencies between features

```
Git project + lock + jar store  ◄── Instance import
   ├─► Instance materialization ─► Launching ─► Console ─► Crash analysis ─► Bisection
   │                                   └─► Default configs ─► Provenance ─┐
   ├─► Config parsers ─► Ignored sections ────────────────────────────────┴─► Live synchronization
   │         └─► Config editor
   ├─► Change summary ─► Pack-aware merging ─► Team review
   └─► Variants ─► Rights checking ─► Publishing

Jar inspection
   ├─► Dependencies ─► Problems panel
   ├─► Index ─► Navigation, reference validation
   ├─► KubeJS types ─► Script completion and checking
   └─► Client/server detection ─► Server pack
```

---

## 12. Risks

| Risk | Response |
|---|---|
| Scope too broad | One step shipped and used before moving on to the next |
| CurseForge API terms | Written confirmation; the core stays usable with Modrinth and local files |
| Unstable or incomplete default configs | Few unstable values in prototype 3. Manual review for the files that were never generated |
| Variety of formats | Two families at first, whole-file comparison for the rest |
| Dependency on Prism | Isolate it behind an internal interface: prototype 2 uses only its command line, two instance files, its version metadata and the wrapper command |
| Scripting tools missing on Fabric or recent versions | No core feature depends on them (§1.5) |
| TypeScript server memory on a large pack | Generate only the classes scripts can reach (about 350 MB in prototype 5), allow stopping it during play |
| Generated types drifting from KubeJS | Unknown conversions typed `any`, comparison with ProbeJS on each KubeJS version |
| GPUI before 1.0, gpui-kit 1.0 very recent | Pinned versions, engine independent of the interface |
| gpui-kit depends mostly on one company | Apache-2.0 license: a fork remains possible |
| IDE tools we have to write ourselves | Minimal version of each in step 1, Zed as a reference |
| Dependency under a license incompatible with the GPL | Automatic license check on every addition |
| Instance formats changed by launchers | Import possible from the folder contents alone |
| Wrong metadata (license, side) | Confidence level and manual override |

---

## 13. Decisions

### Made

- Name: Grindstone IDE.
- Standalone application, with the look of a classic IDE.
- Rust for the whole application, GPUI and gpui-kit for the interface.
- GPL-3.0-or-later license.
- Solo authors and teams, developers or not.
- NeoForge and Fabric, from Minecraft 1.21 onwards.
- No compatibility with Pakku.
- Importing existing instances from the first version.
- Player-side updates out of scope.
- CurseForge key supplied by each user at first; a key for Grindstone to be requested, the code being ready for it.
- Microsoft sign-in and game installation left to Prism Launcher by default, and possible in the IDE once the application is accepted.
- Plugins in JavaScript, without access to the computer, allowed one by one by the user.
- NeoForge test pack: [Breizh Craft S2](https://github.com/Breizh-Esport/Breizh-craft-s2).
- Project language: English, for the interface, the code and the documentation.
- KubeJS types generated from the pack's jars by default, with a ProbeJS export as an optional complement.

### To be made

1. **Fabric test pack**: a real pack on 1.21.1.
2. **Proprietary plugins**: allow them through a written exception to the license, or not? To be settled before accepting outside contributions, because adding it later requires the agreement of all contributors. Such an exception cannot cover code taken from Zed: the two choices are therefore linked.
