# 16. A native-Wayland game is also captured on wlroots-family compositors

Date: 2026-12-21

## Status

Accepted. Amends 15, which limited native-Wayland capture to KDE. Amended by 17,
which puts the overlays above a fullscreen game.

## Context

Decision 15 captured a native-Wayland Warframe on KDE Plasma 6.8 or newer
only, and told everyone else to drop the Proton Wayland launch option. Most
Wayland players who are not on KDE run sway, Hyprland, niri, river, labwc or
another compositor built on wlroots or sharing its protocols, and those
compositors hand capture to ordinary clients without a prompt.

Two families of protocol do the work there. `ext-image-copy-capture` with a
`ext-foreign-toplevel-list` source copies one window, covered or not, into a
shared-memory buffer; wlroots 0.20 (sway 1.12, labwc 0.20), Hyprland 0.54 and
COSMIC offer it. `wlr-screencopy` copies a whole output; nearly every wlroots
compositor, Hyprland and niri offer it. Neither reports a window's position or
its process: a window is found by its app id and title, and its position comes
from the compositor's own IPC (sway, Hyprland, niri) or, for a fullscreen
window, from the output it sits on.

## Decision

A native-Wayland game is captured on a compositor that offers either protocol.
The window copy is used when it exists; otherwise the game's output is copied
and cropped to the game. The game window is matched by app id and exact title,
and placed by compositor IPC where there is one and by its fullscreen output
otherwise.

The KDE backend keeps precedence on KDE, and the X11 path keeps precedence over
both. GNOME remains without native-Wayland capture: it offers neither protocol,
and the portal path stays a separate piece of work.

## Consequences

A third backend sits behind the capture seam, with two ways to grab and two
ways to place. A windowed game on a compositor without IPC can still be grabbed
by its window copy, but has no rect, so the overlays fall back as they do when
the game window is not found.

An output copy contains whatever is drawn above the game, including
FrameForge's own overlays once they reach that layer; the window copy does not.

Overlays above a fullscreen game on these compositors are not solved by this:
sway, for one, stacks only override-redirect X11 windows and layer-shell
surfaces above a fullscreen client, and the overlays are neither.
