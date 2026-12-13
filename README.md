# FrameForge `v4.9.0`

A desktop companion for Warframe on Linux. It shows your inventory, what you can build, what your items sell for and what is worth cracking next, and it puts prices on the relic reward screen while you play.

**FrameForge only reads.** It does not modify the game or automate anything in it. It is built for Warframe running through Steam (Proton); on Windows, use [the original FrameForge](https://github.com/WyrmStudios/FrameForge/releases).

## What it does

| Tab | What you get |
|---|---|
| Inventory | Everything you own, read from the running game, with a log of what changed |
| Foundry | Every craftable item with its ingredients, what you are missing and which relics drop it |
| Mastery | What you have mastered, what is left, and the quickest way to a target Mastery Rank |
| Companions | Your Sentinels, MOAs, Hounds, Kubrows, Kavats and the rest, with their looks and traits |
| Market | Platinum prices for Prime parts and mods from [warframe.market](https://warframe.market), and which duplicates you can sell |
| Trading | Manage your warframe.market listings, copy trade whispers, and have listings updated when a trade goes through in game |
| Relics | Drop tables with prices and ownership, plus a planner that tells you which relics are worth opening or refining |
| Relic overlays (in game) | On the relic selection screen, the best relics to bring; on the reward screen, the platinum and ducat value of each reward |
| Rivens | Rates a riven's stats against the community riven spreadsheet while you roll |
| Timers | World cycles, resets, Baro, fissures and more, with desktop notifications for fissures you are waiting on |
| Arbitrations | The upcoming schedule, alerts for nodes you like and a history of your runs |
| Statistics | Your trades and platinum income over time |

[docs/FEATURES.md](docs/FEATURES.md) describes each of these in detail.

## Install

You need a current distribution: Ubuntu 24.04, Debian 13, Fedora 40 or newer. On older ones, such as Debian 12, the app installs but does not start.

Download one package from [Releases](../../releases):

| Package | Install | Updates |
|---|---|---|
| `.deb` (Debian, Ubuntu, Mint) | `sudo apt install ./FrameForge_*.deb` | Download and install the new `.deb` |
| `.rpm` (Fedora, openSUSE) | `sudo dnf install ./FrameForge-*.rpm` | Download and install the new `.rpm` |
| `.AppImage` (everything else) | `chmod +x FrameForge_*.AppImage`, then run it | The app offers new versions when it starts |

## Getting started

1. **Start FrameForge.** The first launch downloads the item list and prices, which takes a moment. Foundry, Market, Relics, Timers and Arbitrations work right away, without the game.
2. **Start Warframe through Steam.** FrameForge finds the game on its own. Trade detection and the overlays need it running.
3. **Turn on live inventory** if you want it: open Settings → General and enable **Memory Scanner**. It is off by default; [Is it safe?](#is-it-safe) explains why. Inventory, Mastery and Companions stay empty without it.
4. **Log in to warframe.market** if you trade: open Market → Trading and sign in. Listings, whispers and status automation need this.
5. **Play.** The relic overlays appear when you reach the relic selection or reward screen. For rivens, click **Check Riven** on the riven screen.

## Troubleshooting

### The inventory stays empty or the scanner reports a permission error

Most distributions stop one program from reading another's memory. Allow it with:

```sh
sudo sysctl -w kernel.yama.ptrace_scope=0      # until the next reboot
echo 'kernel.yama.ptrace_scope = 0' | sudo tee /etc/sysctl.d/10-ptrace.conf   # for good
```

**The setting is system-wide:** afterwards any program you run can read the memory of your other programs. If you would rather not allow that, leave it alone and do without the Memory Scanner.

### FrameForge does not find the game's log

Steam, Flatpak Steam, Lutris and plain Wine installs are found automatically. For anything else, set the path to `EE.log` in Settings → Overlays.

### The warframe.market login is forgotten after a restart

"Remember credentials" needs a password manager the desktop provides: GNOME Keyring, KWallet, or KeePassXC with Secret Service turned on. Without one the option is hidden.

### Clicking an overlay button does nothing

Alt-Tab out of the game first. Warframe holds on to the mouse until it loses focus.

### Anything else

Settings → Debugging opens the log folder. Attach the logs to a [bug report](../../issues).

## Is it safe?

FrameForge never writes to the game, injects nothing into it and sends no data anywhere except the services it gets data from: warframe.market, Warframe's public world state, and the community item and price lists. There is no FrameForge server and no telemetry. Everything it stores stays on your computer.

Two features are in a grey area of Warframe's EULA. **Both are off until you turn them on**, and both show a warning first:

- **Memory Scanner** reads your inventory out of the running game. It only reads, the same way Overwolf apps do.
- **Warframe API** asks Digital Extremes' servers for your inventory, using the session of the game you are already running. DE can see these requests and has not approved them. Your password is never read or sent. It does not work for console accounts.

Everything else runs on public data. Your warframe.market login is kept in your desktop's keyring, and only if you tick "Remember credentials".

The source is public under GPLv3, so you can check all of this or build it yourself.

## About this fork

This is the Linux version of [WyrmStudios/FrameForge](https://github.com/WyrmStudios/FrameForge), kept as a fork because upstream does not ship a Linux build. It follows upstream's releases and version numbers, and fixes that are not Linux-specific go back upstream.

The overlays and several fixes started from [xamionex/FrameForge-Linux](https://github.com/xamionex/FrameForge-Linux) and were reworked here. Bugs in that code are ours now, so report them in [this repository's issues](../../issues).

## Building and contributing

[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) covers building from source. Bug reports, feature requests and pull requests are welcome through [Issues](../../issues); for a large change, open an issue first.

## License

GPLv3, see [LICENSE](LICENSE). Third-party components are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

*FrameForge is not affiliated with Digital Extremes Ltd. Warframe is a trademark of Digital Extremes Ltd.*
