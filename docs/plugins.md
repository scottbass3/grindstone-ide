# Writing a plugin

A plugin adds checks, commands, forms and ways to send the pack to Grindstone IDE. It is written in JavaScript, and runs in the application as well as on the command line.

Two examples can be copied: [Script tools](../examples/plugins/script-tools) and [Discord news](../examples/plugins/discord-news). They are under the MIT license.

## Files

A plugin is a folder with two files. Nothing else is read.

| File | Content |
|---|---|
| `plugin.toml` | What the plugin is, and what it asks for |
| `main.js` | Its code, in one file |

```toml
id = "script-tools"             # small letters, digits and dashes
name = "Script tools"
version = "1.0.0"
description = "Finds what was left to do in the scripts."
license = "MIT"
api = 1                         # version of this interface
permissions = ["project:read", "network:discord.com"]

[secrets]                       # optional
webhook = "Address of the webhook of the channel"
```

Install it from the Plugins page, or with `grindstone plugin install <folder>`. It does nothing until the user allows it, and it has to be allowed again whenever one of its two files changes.

## Permissions

| Permission | What it opens |
|---|---|
| `project:read` | Name, versions and mods of the pack, and the files of `content/`. Personal files, such as the key of KubeJS's web server, stay hidden |
| `project:write` | Changing the text files of `content/` |
| `network:<server>` | Requests to this server, over https only. Redirections are not followed |

There is nothing else: no access to the rest of the computer, to other programs, or to the accounts and keys of the IDE.

## Extensions

`main.js` registers what it adds. `id` and `title` are always needed. Functions can be `async`.

```js
// A button on the Plugins page.
grindstone.command({ id, title, run() {} });

// Problems to show with the others, looked for again each time files change.
grindstone.check({
  id,
  title,
  run() {
    return [{ severity: "error", message: "…", path: "config/a.json", line: 3 }];
  },
});

// A form instead of the text of a file.
grindstone.view({
  id,
  title,
  file: "config/a.json",
  open(text) {
    return [{ key: "size", label: "Size", type: "number", value: 3, help: "In blocks" }];
  },
  save(text, values) {
    return newText;
  },
});

// A way to send the pack, on the Publish page.
grindstone.deployment({ id, title, run() {} });
```

- `severity` is `error`, `warning` or `info`.
- `type` is `text`, `number`, `boolean` or `choice`. A choice has its `options`.
- Commands and deployments can run for 10 minutes, checks and forms for 10 seconds. A plugin has 256 MB of memory.
- Checks and forms cannot use the network nor write files: only a command or a deployment, which the user starts, can.

## Functions

| Function | Result |
|---|---|
| `grindstone.pack()` | `name`, `version`, `minecraft`, `loader`, `loaderVersion`, and `mods`. A mod has `key`, `name`, `file`, `sha512`, `disabled`, `optional`, `note` and `page` |
| `grindstone.files(start)` | Paths in `content/` that begin with `start` |
| `grindstone.read(path)` | Text of a file, or `null` if there is none |
| `grindstone.write(path, text)` | Changes a file. Nothing is written if the command fails later |
| `grindstone.secret(name)` | A secret of `plugin.toml`, typed by the user and kept in the system keychain |
| `grindstone.fetch(url, { method, headers, body })` | `{ ok, status, text }`. An object given as `body` is sent as JSON |
| `grindstone.upload(url, { method, headers, archive })` | The same, with an archive of the pack as the body: `modrinth`, `curseforge` or `server` |
| `grindstone.log(…)` | A line for the user, like `console.log` |

They answer at once: `await` is not needed.

`upload` refuses an archive that contains files the user may not distribute. Their checks on the Publish page decide.

## License

The IDE is under GPL-3.0-or-later. Whether a plugin under a proprietary license can be distributed is [not decided yet](design.md#to-be-made): choose a license compatible with the GPL.
