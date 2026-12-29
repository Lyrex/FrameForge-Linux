# 15. A native-Wayland game is captured on KDE only

Date: 2026-12-21

## Status

Accepted. Amended by 16, which adds wlroots-family compositors, and by 19,
which adds the portal.

## Context

FrameForge finds the game by its X11 window and grabs the window's
pixels. That covers Warframe under Proton's X11 driver, on an X11 or a
Wayland desktop, where the game is an XWayland client.

Setting `PROTON_ENABLE_WAYLAND=1`, which Proton HDR needs, switches
Proton to Wine's Wayland driver and disables the X11 one. The game then
has no X11 window, and everything that reads the screen fails: reward
OCR, the fissure era read that opens the relic picker, the riven check,
the diagnostics screenshot, and the window rect the overlays place
themselves from.

Capturing a Wayland window needs the compositor's cooperation, and
compositors disagree on how to give it. The portable answer is the
desktop portal's screen-sharing interface over PipeWire: it shows the
user a window picker, requires a stream whose start has to be timed
against a window the app cannot see, adds a runtime library, and leaves
open how reliably a stored choice is reused on the next game start.

KDE Plasma 6.8 opened a shorter path. KWin used to hide its window
listing and its capture interfaces from any client whose executable did
not match a desktop file that requested them, which no AppImage could
satisfy. It now restricts them to sandboxed clients only, having
concluded the desktop-file check was pseudo-security. On Plasma 6.8 and
newer, an ordinary application can list windows with their pid and
geometry and capture one by its id, with no prompt, no picker, no stream
to manage and no new runtime library — including while the window is
covered.

## Decision

FrameForge captures a native-Wayland Warframe on KDE Plasma 6.8 or newer,
and nowhere else. The X11 path stays the default and is used whenever the
game has an X11 window.

The backend is chosen from the game process: the Wayland driver is
visible in the process's own mappings. There is no setting, because a
setting could only let a player select the option that does not work.

On any other Wayland desktop, a native-Wayland game fails capture with a
message naming the cause and the fix — the launch option to remove so the
game runs under XWayland again.

The portal path is deliberately not built. It is the only option for
GNOME, for wlroots compositors and for Plasma before 6.8, and it may be
built later as its own piece of work.

## Consequences

Players on Proton HDR keep every feature on KDE and lose the screen-reading
ones elsewhere until they drop the Wayland launch option. Inventory,
mastery, trade detection and the timers are unaffected anywhere, since they
read the process and the game's log rather than the screen.

Capture carries two backends behind one seam. A third is two functions:
grab the window as packed pixels, report its rect.

The overlays stay XWayland windows. Wayland gives a client no say in where
its surfaces go, which is why the app forces the X11 backend for its own
windows in the first place, and that reasoning is unchanged by the game's
driver.
