# 17. Overlays are unmanaged X11 windows on Wayland compositors other than KDE and Hyprland

Date: 2026-12-22

## Status

Accepted. Amends 16, which left overlays above a fullscreen game unsolved.
Amended by 18 for niri.

## Context

The overlays are XWayland windows with a dock window type, or KDE's
critical-notification type on KDE. sway ignores the dock type, tiles the
overlay and hides it beneath a fullscreen game, whichever driver the game runs
on. Above a fullscreen window it draws only override-redirect X11 windows and
layer-shell surfaces.

A layer-shell surface needs a native Wayland window, while the app runs on
GDK's X11 backend so it can place its windows. It would mean rendering the
overlays off screen and forwarding their input.

## Decision

In a Wayland session the overlays are override-redirect windows, with two
exceptions. KDE keeps its critical-notification type, which works. Hyprland
keeps the managed dock window: it floats one above a fullscreen window without
focusing it, and would focus an unmanaged one.

X11 sessions are unchanged, because an X11 window manager may raise the game
over an unmanaged window.

## Consequences

sway draws the overlays above a fullscreen game at the coordinates asked for,
and clicks pass through the reward band. By their source, labwc, river, COSMIC
and GNOME do the same.

An unmanaged window never gets keyboard focus. No overlay takes keyboard input.

niri runs X11 windows through xwayland-satellite, which gives an unmanaged
window a position only relative to another X11 window. Over a native-Wayland
game there is none, so niri places the overlay as an ordinary window. That case
needs layer-shell.
