# 18. Overlays are layer-shell surfaces on niri

Date: 2026-12-22

## Status

Accepted. Amends 17, which left the overlays misplaced on niri.

## Context

niri runs X11 windows through xwayland-satellite, which cannot place an
overlay over the game. niri draws only the overlay layer above a fullscreen
window. It also gives no position for a window it tiled, and offers no window
copy, so a tiled game could be neither captured nor covered.

17 expected layer-shell to need off-screen rendering. It does not: a GTK
window can become a layer surface as long as the whole app is a Wayland client.

## Decision

On niri the app runs on GDK's Wayland backend and turns its overlay windows
into layer surfaces with gtk-layer-shell. The library is loaded at run time.
Without it, or with `GDK_BACKEND=x11` set by the player, the app keeps its X11
windows there.

A tiled game is found by its edges in a copy of its output, with a search
ported from WFHelper.

Other compositors keep 16 and 17. They have a working path, and the main
window would lose its restored position on Wayland.

## Consequences

The deb and rpm recommend gtk-layer-shell. The AppImage uses the system's copy.

A tiled game whose edges blend into its surroundings is not found. A search
that fails while the layout is unchanged reuses the last position.
