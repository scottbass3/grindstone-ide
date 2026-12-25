# Access to the platforms

Two features need an agreement that only the person responsible for Grindstone IDE can ask for. The code is ready, and stays off in builds without these values. Nothing here belongs in the repository.

| Value given to the build | What it turns on |
|---|---|
| `GRINDSTONE_CURSEFORGE_KEY` | CurseForge without a key for each user |
| `GRINDSTONE_MICROSOFT_CLIENT` | Signing in, to start the game without Prism Launcher |

```bash
GRINDSTONE_CURSEFORGE_KEY=… GRINDSTONE_MICROSOFT_CLIENT=… cargo build --release
```

Without them, users give their own CurseForge key in the settings, and Prism Launcher starts the game.

Never use the key or the number of another application, even one that is easy to find in its code.

## CurseForge key

Ask for it with the [form of CurseForge](https://support.curseforge.com/support/solutions/articles/9000208346-about-the-curseforge-api-and-how-to-apply-for-a-key), once a first version can be shown. Have these points confirmed in writing (see [§6.2](design.md#62-curseforge-api)):

1. The IDE keeps the mods of a user on their own computer, like a launcher. It has no mirror and no proxy.
2. The source code is public, and the key is only added to official builds. Anyone can still extract it from there: is this accepted, as it is for other open source launchers?
3. The IDE prepares packs for CurseForge, and for other platforms too.
4. Mods whose author refuses other applications are never downloaded: the IDE opens their page.

A user's own key always replaces the one of the build.

## Microsoft sign-in

1. **Register an application** in the [Azure portal](https://portal.azure.com), under "App registrations":
   - accounts: personal Microsoft accounts only;
   - no redirection address, because the user types a code on Microsoft's website;
   - in "Authentication", allow public client flows;
   - no client secret.
2. **Ask Mojang to review it**, with the [form for new applications](https://aka.ms/mce-reviewappid). Until they accept it, Minecraft's services refuse it, and the IDE says so.
3. **Build** with the "Application (client) ID". It is a public number, not a secret.
4. **Try it** with an account that owns the game, then with one that does not.

What the IDE does with an account:

- the password is typed on Microsoft's website only;
- the token that renews the session is in the system keychain, and nowhere else;
- the name and the number of the player are in the data folder of the IDE;
- the token of the game is given to Java in a file that only the user can read, deleted once the game has started;
- offline play still needs an account that signed in once.
