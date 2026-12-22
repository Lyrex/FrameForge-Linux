# 19. Other desktops share the game window through the portal

Date: 2026-12-22

## Status

Accepted. Amends 15, which left the portal path unbuilt.

## Context

GNOME and Plasma before 6.8 have no interface that lets an app copy another
window. They share one through the desktop portal: the player picks the window
in a dialog, and the frames arrive over PipeWire.

## Decision

The portal is the last capture backend tried, after KDE's and the wlroots
family's, which need no dialog. FrameForge asks for a window, never a monitor,
at five frames a second, and keeps the newest frame.

Sharing starts at the first capture, or from a button in Settings → Debugging,
so the player can answer before a mission. The desktop's restore token is kept,
and the dialog is skipped while the desktop still recognises the window. After
a refusal no capture asks again for a minute.

libpipewire is loaded at run time. Linking it would make it a requirement for
players who never use this path.

## Consequences

The portal gives a window's size and no position. A fullscreen game is placed
on the one monitor of its size. A windowed game's overlays go to the primary
monitor.

GNOME recognises a window by its application. A game with no desktop file whose
`StartupWMClass` is the window's class (`steam_app_230410` under Steam) gets a
new identity at every start, and the dialog returns each time.

A player who stops the sharing from the desktop's panel stops it until the next
capture, which restores it.

Nothing tells FrameForge which window was picked. The button lets the player
choose again.

The deb and rpm recommend libpipewire.
