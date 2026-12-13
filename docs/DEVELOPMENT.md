# Developing FrameForge

## Building from source

Releases carry the three packages, so building is for development or for a
branch no release covers.

```sh
# Prerequisites: Node.js 20+, pnpm, a Rust toolchain, and the system
# development headers listed in .github/actions/linux-build-deps/action.yml.
# `pnpm test` needs Node 22.6+ (it runs the TypeScript tests through --experimental-strip-types).
git clone https://github.com/Lyrex/FrameForge-Linux.git
cd FrameForge-Linux
pnpm install
```

The frontend and backend are started separately:

```sh
pnpm dev

# In another terminal:
cd src-tauri
cargo run
```

A development run shares its settings, database, caches, logs and
warframe.market login with the installed app. To keep them apart, set
`FRAMEFORGE_ROOT` to an absolute path. FrameForge then keeps everything under
that directory, titles its window "FrameForge Dev" and skips the update check
at launch:

```sh
FRAMEFORGE_ROOT="$HOME/.frameforge-dev" cargo run
```

Packages build with the normal command:

```sh
NO_STRIP=true pnpm tauri build   # deb, rpm and AppImage in src-tauri/target/release/bundle/
```

`NO_STRIP=true` is only needed for the AppImage: linuxdeploy ships an old
`strip` that cannot read the `.relr.dyn` sections modern distributions use, and
it aborts the bundle when it meets one. Building only `deb` and
`rpm` (`--bundles deb,rpm`) does not need it.

Warframe must be running through Steam Proton. `EE.log` is read from the
Proton prefix, and memory scanning reads the game process with
`process_vm_readv`, which requires `kernel.yama.ptrace_scope` to permit
same-user process access. Staying logged in to warframe.market needs a Secret
Service provider such as gnome-keyring, KWallet or KeePassXC; without one the
**Remember credentials** control is hidden.

Release builds need glibc 2.39 or newer at runtime, which is why the packages do not start on Debian 12.

Upstream releases are merged in tag by tag, see [UPSTREAM-SYNC.md](UPSTREAM-SYNC.md); `main` is not rewritten.

## Tech stack

| Layer | Technology |
|---|---|
| Frontend | React 19, TypeScript 6, Vite 7 |
| Desktop shell | Tauri 2 |
| Backend | Rust 2021 edition |
| Database | SQLite (local only) |
| Platform | `/proc` memory reads, X11 window capture, Tesseract OCR, Secret Service |

## Where data is stored

All data is stored locally, in the XDG directories (defaults shown):

| Directory | Contents |
|---|---|
| `~/.config/frameforge/` | Settings |
| `~/.local/share/frameforge/` | Database and warframe.market auction IDs |
| `~/.cache/frameforge/` | Downloaded catalogues, prices, images and OCR models |
| `~/.local/state/frameforge/` | Logs and debug output (`Debugging/`) |

The WFM session token is saved in the desktop's Secret Service keyring if **Remember credentials** is on.
