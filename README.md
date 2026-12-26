<div align="center">

<img src="packaging/icon.svg" width="128" alt="">

# Ultimate Commander

**A fast dual-pane file manager for Linux, macOS and Windows,
in the spirit of Total Commander.**

[Features](#features) · [Screenshots](#screenshots) · [Installing](#installing) · [Building](#building) · [License](#license)

![The main window: two panels with files, some of them marked](docs/screenshots/main.png)

</div>

Two panels, a key for everything, and nothing that makes you wait: copying and
searching run in the background, servers and archives open like directories. The
keys are those of Total Commander, so your fingers already know them. It is a
native program written in Rust, drawn by the graphics card with
[GPUI](https://www.gpui.rs/). No browser inside.

> [!WARNING]
> This is an early version. It has many automated tests on all three systems, but
> few people have used it so far. Try it first on files that you have a copy of.

## Features

### One program on three systems

The same panels, keys and tools on **Linux, macOS and Windows**, and on each of
them what belongs there: the trash, icons, disks as they come and go,
permissions and ACLs, Finder tags, NTFS streams. Copies within one Btrfs, XFS,
APFS or ReFS volume are cloned and done at once.

### Servers

**SFTP, SCP, FTP and FTPS, WebDAV** (also Nextcloud) **and S3** open in a panel
like any other directory.

- Keys, agent, `~/.ssh/config`, jump hosts and checking of host keys for SSH
- Interrupted transfers go on where they stopped
- Copying from one server to another, synchronisation, a terminal on the server

### Bring your connections with you

The import reads the configuration of

- **Total Commander**: servers from `wcx_ftp.ini`, the directory hotlist from
  `wincmd.ini`
- **WinSCP**: `WinSCP.ini`, or its registry key exported to a `.reg` file

**including the saved passwords, also those encrypted with a master password**.
You see what was found before anything is stored.

Here all of it is kept in an encrypted vault (Argon2id and XChaCha20-Poly1305).
An encrypted export takes it to your other computer.

### Multi-rename

Masks as in Total Commander (`[N]`, `[N2-5]`, `[C]`, `[Y]-[M]-[D]`…), counters,
regular expressions and changes of case, with a preview of every name. Conflicts
are found before the first file is touched, swapped names (`a` ↔ `b`) work, and
the whole thing can be undone.

![Multi-rename: photos get names from the date and a counter](docs/screenshots/multi-rename.png)

### And the rest of a commander

- **Background transfers** with queues, pause, speed limit, verification and
  questions that wait until you have time for them
- **Search** by name, content (text, regex, hex), size, date and attributes, also
  inside archives, and for duplicate files; the results can be put into a panel
- **Archives as directories:** ZIP, 7z, tar and single compressed files, RAR
  read-only
- **Viewer** for text, code, hex and images, also of huge files; quick view in the
  other panel
- **Comparing** files side by side and **synchronising** directories
- Tabs, branch view, directory tree, checksums, splitting and combining files,
  occupied space, permissions and owner of whole trees
- Light and dark theme, your own shortcuts, a manual under F1
- Tells you about a new version, by itself only if you allow it; nothing is
  installed behind your back
- **14 languages:** Bahasa Indonesia, Čeština, Deutsch, English, Español,
  Français, Italiano, Polski, Português (Brasil), Українська, हिन्दी, বাংলা,
  简体中文, 日本語

## Screenshots

| Connections, with folders and a filter | Quick view in the dark theme |
|---|---|
| ![List of connections](docs/screenshots/connections.png) | ![Quick view of a source file](docs/screenshots/quick-view-dark.png) |

## Keys to start with

| Key | |
|---|---|
| `Tab` | the other panel |
| `Insert`, `Space`, right button | mark a file |
| `F3` `F4` | view, edit |
| `F5` `F6` `F7` `F8` | copy, move, new directory, delete |
| `Alt+F7` | search |
| `Ctrl+M` | multi-rename |
| `Ctrl+F` | connections |
| `Ctrl+D` | favourite directories |
| `Ctrl+Q` | quick view |
| `F1` | the manual, with all the others |

On a Mac most shortcuts with `Ctrl` use `⌘`.

## Installing

Download the file for your system from the [releases](../../releases).

**Debian, Ubuntu and their relatives** (from Debian 12 and Ubuntu 22.04):

```bash
sudo apt install ./ultimatecommander_*_amd64.deb
```

On Debian 12 and Ubuntu 22.04 the window may stay black if the graphics card has no
Vulkan driver, for example in a virtual machine. Start the program with OpenGL then:
`VK_ICD_FILENAMES=/none uc`.

**Fedora:**

```bash
sudo dnf install ./ultimatecommander-*.x86_64.rpm
```

**openSUSE:**

```bash
sudo zypper install --allow-unsigned-rpm ./ultimatecommander-*.x86_64.rpm
```

**Windows** (64-bit): unpack the archive anywhere and start `uc.exe`. If SmartScreen stops
it, choose *More info* and *Run anyway*: the program has no paid signature.

**macOS** (Apple silicon): unpack the archive and move *Ultimate Commander* to
*Applications*.

### macOS says that the app cannot be opened

The app is signed only by itself, not with a paid certificate from Apple, so macOS
stops it at the first start: it “could not verify” it, or says that it “is damaged”.
You allow it once:

1. Try to open the app and close the message with *Done*, not *Move to Trash*.
2. Open *System Settings → Privacy & Security* and scroll down to *Security*.
3. Next to the note about *Ultimate Commander* choose *Open Anyway* and confirm it.

If the button is not there, or macOS calls the app damaged, take away the mark that
the browser gave the downloaded file, in the Terminal:

```bash
xattr -dr com.apple.quarantine "/Applications/Ultimate Commander.app"
```

Both skip a check that protects you. Do it only with an app that you downloaded
from the releases here, or [build it yourself](#building): an app built on your own
Mac needs none of this.

## Building

You need [Rust](https://rustup.rs/) (the right version
is chosen by `rust-toolchain.toml`), CMake and:

- **Linux** (Debian, Ubuntu):

  ```bash
  sudo apt install clang lld cmake pkg-config libasound2-dev libfontconfig-dev libwayland-dev libx11-xcb-dev libxkbcommon-x11-dev libzstd-dev libssl-dev
  ```

- **macOS**: the Command Line Tools (`xcode-select --install`)
- **Windows**: the Visual Studio C++ build tools with the Windows SDK

Then, in the directory with the sources:

```bash
cargo run --release -p uc-app
```

To start it like other programs, with its icon:

- **Linux:** `packaging/linux/install.sh` adds it to the menu of applications of
  the current user, `install.sh remove` takes it away.
- **macOS:** `packaging/macos/bundle.sh` makes `target/dist/Ultimate Commander.app`.
- **Windows:** `uc.exe` contains the icon. Keep the directory `manual` next to it.
  `packaging/windows/package.ps1` packs both for other computers.

`packaging/linux/packages.sh` makes the deb and the rpm, after the build below.
All packages of the releases are made by
[GitHub Actions](.github/workflows/release.yml).

`cargo build --profile dist -p uc-app` takes minutes, but the program in
`target/dist` is a sixth smaller and as fast.

## Contributing

Bug reports are the most useful thing now: what you did, what happened, and on
which system.

**Translations.** English and Czech come from the project, the other
languages were translated by an AI and no native speaker has checked them. The
texts are in `locales/<language>/main.ftl` ([Fluent](https://projectfluent.org/))
and `manual.html`. To try a change without building, put `main.ftl` into
`locales/<language>/` in the directory of the settings and start the program
again; the settings window shows at the bottom where that is.

**Code.** Before a pull request:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets
cargo test --workspace
```

| Crate | |
|---|---|
| `uc-core` | files, panels, shortcuts and settings, without a user interface |
| `uc-io` | the local disk and what is special on each system |
| `uc-ops` | copying, moving, deleting, queues, synchronisation |
| `uc-search`, `uc-mrt` | search, multi-rename |
| `uc-net` | SFTP, SCP, FTP, WebDAV, S3 |
| `uc-vault`, `uc-import` | the encrypted vault, import from other programs |
| `uc-archive` | archives as directories |
| `uc-i18n`, `uc-manual` | languages, the manual |
| `uc-ui`, `uc-app` | windows, the program itself |

Tests against real servers run in Docker, see
[crates/uc-net/tests/servers](crates/uc-net/tests/servers/README.md).

## License

Ultimate Commander is free software under the
[GNU General Public License](LICENSE), version 2 or, at your option, any later
version. It comes with no warranty.

Some of the libraries, GPUI among them, are under the Apache License 2.0. It is
compatible with version 3 of the GPL, but not with version 2. A built program,
which contains them, may therefore be passed on only under
[version 3](LICENSE-GPL-3.0) or later.

Total Commander, WinSCP and the names of other products belong to their owners.
This project is not connected with them and contains none of their code.
