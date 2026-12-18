# Apps: permissions and menu entries (a plan)

Two changes to how apps are described and started:

1. **Permissions.** A program says in its own executable what it needs (the
   network, your files, the clock, ...). The shell asks you before it starts
   it the first time and passes only what you allowed. kiln has no ambient
   authority, so a refusal really holds: a program without a `net` handle
   has no way to reach the network server.
2. **App entries.** A package describes its apps in files of their own,
   with an icon, a category, a comment and more, instead of one
   `app: Title | program | args` line in its metadata. The image's apps
   (`/etc/apps` today) move to the same format.

Neither needs the kernel to change. Both build on what is there: the KX
manifest (`lib/kx`), `handle_dup` with fewer rights, directory handles that
reach only what is below them (`fs_confinement`), and tpkg's checks.

## Part 1: Permissions

### What can be asked for

A fixed vocabulary, defined by the OS, not by apps. Each permission is a
handle the shell makes from one of its own, with only the rights the
permission means, under a fixed name:

| Permission | Handle the app gets (name: what it is) | Asked? |
|---|---|---|
| (always) | `display`: the display server, without `SHOW` | no |
| (always) | `data`: `/disk/var/apps/<package>/`, its own read-write folder | no |
| (always) | `files`: its package's `share/<package>/`, read-only | no |
| (always) | `root`: the root (`/fonts`, `/etc`), read-only | no |
| `clock` | `time`: the time service, without `SET` | no (listed) |
| `random` | `rng`: the entropy driver | no (listed) |
| `network` | `net`: the network server | yes |
| `documents` | `documents`: `/disk/home/`, read-write, shared by every app given it | yes |
| `disk` | `disk`: all of `/disk`, read-write | yes, with a warning |
| `start-programs` | the right to spawn (`SPAWN_MAY_SPAWN`) | yes |
| `power` | `acpi`: power off and reboot | yes |

Handles are named for what they are, so an app calls `handle("net")`
rather than walking `arg1..argN` by protocol. A handle never carries
`GRANT` unless the permission needs it, so an app can't hand its network
access to another task. New permissions are added to this table by the
OS, with a new KX minor version.

### In the executable

A new KX manifest table, `requests`: a list of permissions, each with a
reason the prompt shows (at most 80 bytes, UTF-8):

```toml
# the program's Cargo.toml
[package.metadata.kiln]
permissions = [
    { name = "network", reason = "to download pages" },
    { name = "documents", reason = "to save them" },
]
```

- `build-support` reads it and emits the `.kx.manifest` ELF section, as
  boot tasks already have; `elf2kx` stops being given `--no-manifest` for
  programs that have one.
- The table is in the image, covered by its hash, so changing it breaks
  `kx::validate`. Where the image came from is trusted as before (the
  image, or a package fetched over HTTPS). The prompt decides what it gets.
- `kx` checks the table: known names only, each once, a reason for each
  asked-for one, at most 80 bytes. `kxinfo` prints it (`tpkg-server
  check` will too).
- KX 1.1. A 1.0 image asks for nothing: it gets only the "always" row.

### Launching

When the shell starts an app (menu, desktop icon or terminal button):

1. Read and validate the image (it does already), then read `requests`.
2. Look up the grants for this app in `/disk/var/grants/<package>`
   (`<package>` is `image` for the image's own apps). Each line is
   `<program> <permission>`, one per permission allowed.
3. If something asked for isn't allowed yet, show the prompt. Otherwise
   go straight to step 5.
4. **The prompt** is a popup surface the shell draws:
   - the app's icon and title, then "wants to:";
   - one line for each permission that needs asking, with its reason;
   - "clock" and "random" listed in small type;
   - **Allow** and **Don't start** buttons.

   It is all or nothing: an app gets everything it asks for or isn't
   started. Allow saves the grants. Don't start saves nothing, so the
   prompt comes back next time.
5. Make the handles (`handle_dup` with the permission's rights; the fs
   server's `OPEN` for the folders, made first if missing), spawn the app
   with them, and close the shell's copies.

An app is never started with less than it asks for, so a GUI app can
count on its handles being there. Programs run from glaze can still be
given less (below); a ulib helper, `permission("net") -> Option<u64>`,
lets them say clearly what is missing instead of failing later.

**Apps in the image are trusted.** The terminal, for example, asks for
network, documents, disk, clock, random and start-programs in its manifest,
and gets all of them with no prompt. Its glaze then gets those handles
under glaze's usual names, so `tpkg` and `run +net fetch` work in it. This
replaces the `/etc/apps` handle list proposed earlier.

### Everywhere else

- **glaze `run`/`start`**: `+net` and the like are still explicit grants.
  If a program asks for more than it was given and the display server has
  the screen, glaze shows the same prompt (the `permask` program, which
  reads the program's manifest itself): Allow gives it a handle for each
  thing it asks for that glaze holds, by name (`net`, `disk`, `documents`,
  `acpi`, `time`, `rng`, and `root`), as the shell would; Don't start, a
  click outside, or no answer in two minutes leaves it not started. With
  the screen off, glaze prints `run: widgets asks for network (not
  given)` and starts it.
- **Apps that start programs** (`start-programs`): a child gets at most what
  its parent has. Its own manifest can't widen that, and the shell isn't
  involved.
- **tpkg** reads the manifests of a package's programs:
  - `install` says what they ask for (`tpkg: widgets asks for: network`);
  - `upgrade` says what is new (`now also asks for: documents`), and the
    shell's prompt lists only the new ones (refused, the app isn't
    started, and its old grants stay);
  - the index carries the requests, so `tpkg list` shows them before an
    install;
  - `remove` deletes the package's grants and, unless `--keep-data` is
    given, its `/disk/var/apps/<package>/`.
- **`perms`** in glaze lists the grants and takes them back
  (`perms widgets revoke network`): the app's next launch prompts again. A
  Settings app can come later.

### Limits, and what comes later

- **Revoking takes effect at the next launch.** The kernel can revoke
  memory objects but not handles. Revoking access from a running app needs
  either revocable handles in the kernel, or servers that can cut off one
  badge (the network server closing everything a badge opened).
- **Asking at the moment of use.** Android asks when the app first uses a
  permission, not at launch. Here that would be a small broker protocol the
  shell serves: the app calls `REQUEST("documents")`, the shell shows the
  prompt and replies with the handle. It is the same vocabulary and grants
  file, so launch-time prompts can come first and the broker later.
- **Fake prompts.** An app can draw something that looks like the prompt,
  but that grants nothing, since only the shell holds the handles. The
  permissions themselves come only from the validated image, never from an
  app entry or a command line.

## Part 2: App entries with extra data

### The entry

An app entry is a file in the package: `apps/<package>/<id>.app`, a new
path kind (3, `KIND_APP`), installed to `/disk/apps/<package>/<id>.app`. It
is the same `key: value` text as the metadata:

```
title: Widgets
program: widgets
args: 240 140
icon: icons/widgets.qoi
category: accessories
comment: The toolkit's widgets in a guest book
keywords: form, buttons, guest book
opens: .txt, .md
```

| Key | | |
|---|---|---|
| `title` | required | at most 32 bytes, shown under the icon and in the menu |
| `program` | required | a program in this package's `bin/` |
| `args` | optional | the arguments, as `/etc/apps` gives them now |
| `icon` | optional | a QOI image in `share/<package>/`, at most 128x128; without one, the coloured tile with the initial, as now |
| `category` | required | one of `accessories`, `internet`, `games`, `graphics`, `development`, `system` |
| `comment` | optional | one line, at most 80 bytes: the menu's tooltip and the store's summary |
| `keywords` | optional | for searching the menu later |
| `opens` | optional | file types it opens, for a file browser's "open with" (stored now, used later) |

A package may have several entries (a game with an editor, say). The
`app:` metadata lines go: the format becomes 1.1, and tpk reads 1.0
packages' `app:` lines as entries with category `accessories`, so nothing
already installed breaks.

### Checks (replacing check 8)

At build (`tpkg-server build`), and again on install:
- each entry parses, with the required keys present and the lengths and
  category within limits;
- its `program` is a `bin/` file of the same package;
- its `icon` is a `share/<package>/` file of the same package that decodes
  as a QOI image of at most 128x128;
- the ids are unique within the package.

### Icons

QOI ("Quite OK Image") on the device: lossless RGBA, and its decoder is
about 100 lines of `no_std` code in `gfx`, with no zlib. Recipes name a
PNG; `tpkg-server build` (std, with the `png` crate) converts it to QOI and
checks its size, so authors never see QOI:

```toml
[apps.widgets]
title = "Widgets"
program = "widgets"
args = "240 140"
icon = "server/recipes/widgets/icon.png"   # becomes share/widgets/icons/widgets.qoi
category = "accessories"
comment = "The toolkit's widgets in a guest book"
```

`gfx` scales an icon to the tile (64 px on the desktop, 24 px in the menu)
with tiny-skia's pattern fill, and later picks a 2x icon for the scale
factor.

### The shell

- **Reading entries:** `/apps/*/*.app` (the image's own, replacing
  `/etc/apps`), then `/disk/apps/*/*.app`. A broken entry is skipped with a
  line on the console, never a crash.
- **The menu** groups entries by category under small headers, and
  scrolls when it is taller than the screen. A search field
  (title and keywords) can come later.
- **The desktop** shows only the entries you pin (right-click in the
  menu: "Pin to desktop"; on an icon: "Unpin"). A package can't put an
  icon there: new apps appear in the menu only. Pins are kept in
  `/disk/var/shell/desktop`; until that file exists, the image's apps
  (the terminal) are pinned.
- **Launching** goes through Part 1. The prompt shows the entry's icon and
  title. Its args come from the entry; its permissions never do.

## Order of work

Each step leaves `make test` passing.

1. **KX `requests`** (*done*): the table, its checks, `build-support`
   writing the section from `Cargo.toml`, `kxinfo` printing it; host tests
   in `lib/kx` and `user/build-support`. KX 1.1 locates the table with the
   six header bytes 1.0 kept reserved and zero (a u16 count at 90, a u32
   offset at 92), so a 1.0 image reads as one that asks for nothing. Each
   entry is 8 bytes: the permission's number (u16, from 1 in the table's
   order), two reserved bytes, the reason (a string). Numbers ascend, so
   none repeats. fetch and tpkg ask for theirs.
2. **Named handles and the "always" set**: the shell spawns apps with
   `display`, `data`, `files` and `root` by name; ulib's `permission()`;
   apps move off positional `arg1`/`arg2`. No prompts yet.
   *Done*: the shell gives `display` (without `SHOW`), `root` (read-only),
   and with `/disk` `data` (`var/apps/<package>/`, made if missing; `image`
   for `/etc/apps`'s) and `files` (`share/<package>/`, read-only, if there
   is one); ulib has `app_handle(name, n)`, which falls back to `argN` for
   programs glaze starts with `+h`, and `permission(name)` (the handle for
   network, documents, disk, power, clock, random). demo, term, fonts and
   widgets use them. `files` is untested: no package app has a `share/` yet.
3. **Grants and the prompt** (*done*, but for icons: the popup shows the app's title; `gfx::prompt`, checked pixel for pixel by `gfxref prompt`; the grants are `/disk/var/grants/<package>`; image apps are trusted, and the terminal asks for network, /disk, start-programs, clock and random in its manifest and passes the handles to its glaze under glaze's names; handles an app can't hand on have `GRANT` stripped; a dismissed prompt counts as Don't start; `-s` in /etc/apps is gone, start-programs comes from the manifest): the grants file, the prompt surface (with a
   `gfxref prompt` reference for the GUI test), Allow and Don't start, image
   apps trusted. The terminal gets net, `/disk` and the rest, which fixes
   the missing internet in it. Tests: a package app asking for network,
   allowed (started, and not asked again), refused (not started, asked
   again next time), asked again after an upgrade that wants more.
4. **tpkg and glaze** (*done*: `run`/`start` print `<prog> asks for <permission> (not given)` for what a program asks for and wasn't given, by `+net`, `+diskfs`, `+acpi` and `-s`, and still start it; `tpkg install` prints `<prog> asks for: ...` and `upgrade` `now also asks for: ...` before writing anything; the index carries them as `asks: <program>: <permissions>` lines, written by `tpkg-server index`, and `tpkg list` shows them under each available package; `tpkg remove` deletes `/disk/var/grants/<package>` and `/disk/var/apps/<package>/`, the latter kept by `--keep-data`; glaze's `perms [<package> [revoke <permission>|all]]` lists the grants and takes them back): install and upgrade print requests, the index
   carries them, `remove` clears grants and data, the `perms` command, and
   `run`'s note.
5. **App entries**: `KIND_APP`, the 1.1 format, the checks, the recipes'
   `[apps.*]`, the image's `/apps/`, and the shell reading both.
6. **Icons**: QOI in `gfx`, the server's PNG conversion, icons for demo,
   fonts, widgets and the terminal, drawn on the desktop and in the menu.
7. **Categories and pins**: the grouped, scrolling menu; pinning to the
   desktop.

Separately, and small: the `DESKTOP_AT_BOOT` option (*done*: init starts the
shell, from `initrd/etc/init.desktop`, and the shell turns the display on),
off by default so the tests keep booting to glaze.

## Decisions

Decided: a refused permission means the app isn't started, so the prompt
is all or nothing (Allow or Don't start). Optional permissions, which an
app can run without, could be added later as a `required = false` field in
the request, with switches for those alone.

Decided: `documents` is one shared `/disk/home/`, made on first use, so
a file saved by one app opens in another, as on a desktop. An app's
private state goes in its own `data` folder instead, which no other app
can reach.

Decided: a package's apps go in the menu only. Entries have no `desktop`
key; only you put icons on the desktop, by pinning them.

Nothing is left open.
