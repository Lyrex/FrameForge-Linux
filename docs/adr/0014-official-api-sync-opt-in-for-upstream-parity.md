# 14. Official API sync returns as an opt-in, PC only

Date: 2026-12-12

## Status

Accepted. Supersedes ADR-11.

## Context

ADR-11 removed every path to the official companion API. Upstream has since
shipped an opt-in Warframe API inventory sync, and the fork left it out when
it merged upstream v4.7.5. That puts the fork behind upstream on a feature
upstream's users already have.

The reason for ADR-11 has not gone away: API requests are the one thing
Digital Extremes can see server-side, and they have not sanctioned them.

## Decision

Bring the sync back for parity with upstream, behind a setting that is off
by default and states the risk next to the switch. The backend refuses the
credential scan and the fetch while the setting is off, so the frontend is
not the only gate.

Only the PC path returns: the session credentials are read from the running
game's memory, the same way upstream does it. The console email/password
login stays out, so the app never handles a password.

API data fills gaps only: a value the memory scanner reported always wins.
The last API response is stored in its own file, never in the scanner's
cache, because that cache seeds the scanner's state at startup and API
values would then pass for scanned ones.

Mastery ranks are the one exception, kept as upstream has them. The API's
ranks go into the Mastery tab's progress record and confirm its equipment
the way a full scan does. They are the account's real ranks from DE's
servers, and writing them lets the Mastery tab work for players whose
scanner never catches the full account. They stay in that record after
the setting is turned off, until the next full scan replaces them.

The setting is stored under a new key, so a value left in settings.json by
a version from before ADR-11 cannot switch it on.

## Consequences

Users who opt in get account data the memory scanner has not captured
(items, mod ranks, rivens, mastery for items no longer owned). In exchange
they carry a server-side footprint the rest of the app does not have.

Console and cross-platform players remain out of scope.

Turning the setting off removes the whole detectable surface without
touching any other feature.
