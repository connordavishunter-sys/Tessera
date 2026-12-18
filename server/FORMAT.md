# tpkg: kiln's packages

`tpkg` installs, removes and lists packages on a running kiln:

```
tpkg install <package>    fetch it (and what it depends on) and unpack it into /disk
tpkg remove <package>     delete its files (refused if an installed package needs it)
tpkg list                 the installed packages, and what the server offers
```

The packages come from a package server: `tpkg-server`, the Rust program in
this folder, run on a host. It builds packages from kiln's programs, writes
the repository's index, and serves both over HTTPS.

This document is the design: the package file (`.tpk`), the repository, how
tpkg trusts what it gets, what installing and removing do, and what is
recorded on the disk.

## 1. The package file: `.tpk`

One package is one file, `<name>-<version>.tpk`. All integers are
little-endian. Offsets are from the start of the file.

```
+--------------------+  0
| header (80 bytes)  |
+--------------------+  meta_off
| metadata (text)    |
+--------------------+  files_off
| file table         |  file_count entries of 48 bytes
+--------------------+  names_off
| names (paths)      |  UTF-8, not terminated, back to back
+--------------------+  data_off
| file data          |  each file's bytes, back to back
+--------------------+  file_size
```

### Header

| Offset | Size | Field | |
| --- | --- | --- | --- |
| 0 | 8 | magic | `\x7fTPK\r\n\x1a\n` (as KX's: catches text-mode and truncated transfers) |
| 8 | 2 | major | 1; a reader refuses another major |
| 10 | 2 | minor | 0; a reader accepts a higher minor |
| 12 | 4 | header_size | 80 |
| 16 | 4 | file_size | the whole file's length |
| 20 | 4 | meta_off | |
| 24 | 4 | meta_len | at most 16 KiB |
| 28 | 4 | files_off | |
| 32 | 4 | file_count | at most 256 |
| 36 | 4 | names_off | |
| 40 | 4 | names_len | |
| 44 | 4 | data_off | |
| 48 | 32 | hash | SHA-256 of bytes `header_size..file_size` (everything after the header) |

The sections come in the order shown, each right after the one before, with
nothing between them and nothing after the data. A package is at most
64 MiB (`file_size` is checked against that before anything else).

### Metadata

UTF-8 text, one `key: value` per line (`\n` ends a line; a value is trimmed;
keys are lowercase). Unknown keys are kept and ignored, so a newer server
can add some.

```
name: hello-net
version: 1.2.0
description: Says hello, over the network
depends: fonts-extra (>= 1.0), libgreet
app: Hello | hello-net | 200 80
```

| Key | | |
| --- | --- | --- |
| `name` | required | 1 to 32 characters `a-z`, `0-9` and `-`, starting with a letter |
| `version` | required | 1 to 4 numbers joined by dots (`1`, `1.2`, `1.2.0`), each 0 to 65535; compared number by number, a missing number counting as 0 (`1.2` = `1.2.0` < `1.10`) |
| `description` | required | one line, at most 80 characters |
| `depends` | optional | packages it needs, comma-separated, each a name with an optional `(>= version)` |
| `app` | optional, repeated | a start-menu entry, as a line of `/etc/apps`: title, program, arguments, separated by `\|`. The program must be one of the package's `bin/` files |

### File table

`file_count` entries, 48 bytes each:

| Offset | Size | Field | |
| --- | --- | --- | --- |
| 0 | 4 | name_off | where its path starts in the names section |
| 4 | 2 | name_len | 1 to 200 |
| 6 | 1 | kind | 1: a program (`bin/`), 2: a data file (`share/`) |
| 7 | 1 | reserved | 0 |
| 8 | 4 | data_off | where its bytes start in the data section |
| 12 | 4 | size | |
| 16 | 32 | sha256 | of its bytes |

The entries are sorted by path, with no two the same. The data is in the
same order as the entries, each file right after the one before it, so the
data section's length is the sum of the sizes.

### Paths

A path is relative to the install root, `/disk`. It is made of components
separated by `/`, each 1 to 64 characters `A-Z`, `a-z`, `0-9`, `.`, `_` and
`-`, never `.` or `..`. Only two places are allowed:

- `bin/<program>.kx`, kind 1: a program. It must be a valid KX image (the
  checks the kernel's loader makes, `kx::validate`), and KX's own hash
  must match.
- `share/<package name>/...`, kind 2: data files, in a directory named
  after the package (fonts, wasm modules, anything the program reads).

So a package can't put files in `/disk/etc`, or in another package's
`share/`, or over a file another package installed.

### Checks

A reader (tpkg, and the server's own `check`) refuses a package unless all
of these hold, and checks them before writing anything:

1. the magic, `major` 1 and `header_size` 80;
2. `file_size` is the file's length, at most 64 MiB;
3. the sections are in order and contiguous, as above, all within the file;
4. the header's hash matches;
5. the metadata is UTF-8, has `name`, `version` and `description`, and each
   value is valid as above;
6. each entry's path is valid, its kind matches its place, the entries are
   sorted and distinct, and the data offsets and sizes chain exactly;
7. each file's SHA-256 matches; each program is a valid KX image;
8. each `app` names a program in the package.

## 2. The repository

The server serves:

```
/index                          the packages it offers
/packages/<name>-<version>.tpk  the packages
```

`index` is UTF-8 text. Its first line is `tpkg-index 1`. Then one block per
package, blocks separated by an empty line, each with the package's
metadata (the same keys and values as in its `.tpk`) and three more, then an
`asks` line for each program that asks for something the user is asked about
(`tpkg-server index` reads them from the programs' KX manifests):

```
tpkg-index 1

name: hello-net
version: 1.2.0
description: Says hello, over the network
depends: libgreet
app: Hello | hello-net | 200 80
file: packages/hello-net-1.2.0.tpk
size: 48213
sha256: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08
asks: hello-net: network, documents
```

The index may hold several versions of one package; tpkg takes the
highest one that satisfies what is asked. The index's metadata must match
the `.tpk`'s exactly. tpkg checks that after fetching it, with the
`size` and `sha256`, so `list` and dependency resolution can trust the
index without fetching every package.

## 3. Trust: HTTPS

tpkg talks to the server over HTTPS only, with fetch's TLS (rustls, the
server's certificate checked for its name and the time). Whoever can serve
on that name with a trusted certificate is trusted to say what a package
holds; the hashes protect against damage, not against the server.

Which certificate authorities tpkg trusts is set in `/etc/tpkg.conf`:

```
server https://10.0.2.2:8443
ca /etc/tpkg/ca.pem
```

- `server`: the repository's URL (no plain `http://`).
- `ca`: a PEM file of the authorities to trust instead of the web's roots
  (webpki-roots). Without it, the server needs a certificate from a public
  CA.

A local server makes its own CA. `tpkg-server init` writes a CA and a
server certificate for the host's names and addresses (10.0.2.2, as the
guest sees the host, among them), into `server/state/`. When
`server/state/ca.pem` exists (the first `make` runs `init` if not), `make` puts it in the initial ramdisk as
`/etc/tpkg/ca.pem`, and `/etc/tpkg.conf` names it. The CA's private key
never leaves `server/state/`.

## 4. Installing and removing

**install `<name>`**:

1. Fetch the index.
2. Work out what to install: the highest version of `name`, then
   everything it depends on that isn't installed already at a version that
   satisfies the dependency, recursively. A dependency the index can't
   satisfy, or a cycle, stops it before anything is fetched. An installed
   package that is too old for a new dependent is reported (`tpkg
   upgrade` it first).
3. Fetch each package, check its size and SHA-256 against the index, and
   check it fully (section 1's checks).
4. Check that none of its files is already on the disk, whether another
   package installed it or not (an upgrade may replace its own).
5. Install the dependencies first, then the package. Each package is
   installed as:
   1. write its files to `<path>.tpkg-new`, so a half-written file is
      never taken for a program;
   2. record the package in `/disk/var/tpkg/<name>` (section 5), the
      files' paths and hashes in it: written as `<name>.tpkg-new` and
      renamed over the old record, so it is always one or the other;
   3. rename each `.tpkg-new` file into place (the file system's
      `RENAME`, one chunk each, replacing an upgrade's old file);
   4. for an upgrade, delete the old files the new version doesn't have,
      which the record lists as `removing`, and the `share/` directories
      they leave empty; then write the record without them.

   If kiln stops partway, the record says which files belong to the
   package. Each tpkg run first puts that right: a `.tpkg-new` file whose
   SHA-256 is what its package's record says is renamed into place (the
   record was written); any other `.tpkg-new` file, or record, is
   deleted (an upgrade stopped before its record: the old version stands).
   A package with a file still missing is undone; `removing` files are
   deleted.

**upgrade [`<name>`]**: the package named, or every installed one, to the
highest version the index has, if it is higher. What the new versions
need is planned as for an install, except that an installed dependency
too old for them is upgraded too (to its highest version) rather than
refused; missing ones are installed as dependencies. Everything is
fetched and checked first, then installed in that order, dependencies
first, each as above. An upgraded package keeps whether it was asked for
or came as a dependency. Dependencies only set minimum versions, so an
upgrade never breaks a package that needs the one upgraded.

Programs land in `/disk/bin`, where init and glaze's `run` already look.
An `app` line shows the program in the desktop's start menu: the shell
reads `/disk/var/tpkg/*` for `app` lines after `/etc/apps`.

**remove `<name>`**: refused if another installed package depends on it
(the refusal names them). Otherwise delete the package's files, then
empty `share/<name>/` directories, then its record. Then the shell's side
of the app: its grants (`/disk/var/grants/<name>`, so a reinstall asks
again) and its data (`/disk/var/apps/<name>/`), unless `--keep-data` is
given. Packages installed only as dependencies stay; `tpkg list` marks
them.

**list**: the installed packages (name, version, whether asked for or a
dependency, size on disk), then the index's packages that aren't
installed, or are at a newer version than the installed one, each with
what its programs ask for (`asks`), so you see it before an install.

## 5. On the disk

`/disk/var/tpkg/<name>` records one installed package: its metadata from
the `.tpk`, then:

```
installed: explicit          (or: dependency)
package-sha256: <the .tpk's SHA-256>
file: bin/hello-net.kx 9f86d081...
file: share/hello-net/greeting.txt 2c26b46b...
removing: share/hello-net/old.txt   (an upgrade's old file, until deleted)
```

It is the whole database: `list` reads the records, `remove` deletes
the files they name, `upgrade` compares their versions with the index's,
and dependency checks read their `depends`.

## 6. The server: `tpkg-server`

A std Rust program (a workspace member, built for the host), with a
library crate the kiln side shares (`lib/tpk`: the format, its checks, and
version and dependency parsing, the index, records and the install plan;
`no_std` with `alloc`, so tpkg and the server share all of it).

```
tpkg-server init [--state DIR] [--force]     make the CA and the server's certificate (server/state/)
tpkg-server build [--repo DIR] <recipe>...   build .tpk files from recipes, into build/repo/packages/
tpkg-server index [--repo DIR]               write build/repo/index from the packages there
tpkg-server check <file.tpk>...              run section 1's checks
tpkg-server serve [--repo] [--state] [--port 8443] [--bind 127.0.0.1]
                                             serve the repository over HTTPS (--port 0: any free
                                             port; it prints the one it took)
```

`make packages` builds every recipe and the index; `make serve-packages`
serves them on port 8443, where `/etc/tpkg.conf` looks. QEMU's user
networking forwards the guest's 10.0.2.2 to the host's 127.0.0.1.

A recipe, `server/recipes/<name>.toml`, names the package's metadata and
where its files come from (built programs in `build/kx/`, files in the
tree):

```toml
name = "hello-net"
version = "1.2.0"
description = "Says hello, over the network"
depends = ["libgreet"]
apps = ["Hello | hello-net | 200 80"]

[files]
"bin/hello-net.kx" = "build/kx/hello-net.kx"
"share/hello-net/greeting.txt" = "server/recipes/hello-net/greeting.txt"
```

`make packages` builds every recipe and writes the index; `make
serve-packages` serves them, for `make run` to reach at
`https://10.0.2.2:8443`.
