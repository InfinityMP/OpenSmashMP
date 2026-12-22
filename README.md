# OpenSmashMP

An online server for [OpenSmash-Ultimate](https://github.com/OpenSmash-Ultimate/OpenSmash-Ultimate), the native PC
port of *Super Smash Bros. Ultimate*: a lobby and relay for its netplay, and a game server for its Online mode
(Quickplay and Battle Arenas). It is being adapted so that players can use it with their Infinity account.

**Almost all of the code here was written by the OpenSmash-Ultimate and WindowSmash authors.** See
[Credits](#credits).

> Status: early work. The server is being written in Rust, in `rust/`. Its reference is the last public version of
> OpenSmash's own server, from 18 November 2026, which is kept here in Python. The lobby, relay, results and Online mode
> are written and tested with simulated players; they have not been tried with the real game yet. There is no public
> Infinity server for this game yet.

## Credits

This server comes from OpenSmash-Ultimate, where it lived under `tools/` until
[pull request #484](https://github.com/OpenSmash-Ultimate/OpenSmash-Ultimate/pull/484) moved it out (commit
[`25b2e99`](https://github.com/OpenSmash-Ultimate/OpenSmash-Ultimate/commit/25b2e99)). This repository holds the 36
files that commit removed, as they were in the commit before it, with their history: each imported commit keeps its
author, date and message. Commit ids differ from the original ones because only these files were exported.

| Who | What |
| --- | --- |
| **Denkishi** | Battle Arenas, the GSP leaderboard and match counts, rollback for Quickplay, direct paths through more routers, the status pages, the Discord tools and the deployment scripts |
| **Levi Ladden ([SNO2207](https://github.com/SNO2207))** | [WindowSmash](https://github.com/OpenSmash-Ultimate/WindowSmash), where this server began: the lobby and relay, direct connections, the NEX game server, protocol SN versions 2 and 3, and support for ssbu-recomp's games |
| **Victor Navega** | Repository maintenance |
| [**ssbu-recomp**](https://github.com/OpenSmash-Ultimate/ssbu-recomp) | Protocol SU, the room browser, matchmaking and rollback relay that SN version 3 follows |

`git log` has the details, including the co-authors named in commit messages. `git shortlog -sn` counts commits.

Thank you to everyone who worked on it. If you are one of the authors and want a credit corrected, please open an issue.

OpenSmashMP is a separate project. It is not run, supported or endorsed by OpenSmash-Ultimate: please report problems
with this server here, not to them.

### What changed here

The imported files are unmodified up to the commit "Add a README with credits". Everything after it is a change made in
this repository, listed with its date in `git log`.

## The server (Rust)

| Path | What it is |
| --- | --- |
| `rust/lobby` | The lobby and relay: protocol SN versions 2 and 3, lobby tickets, rooms, matchmaking, rollback messages |
| `rust/rules` | What a match report must say, what a match is worth, and the players' results and records in SQLite |
| `rust/server` | The program, `opensmashmp`: the lobby's UDP port, and on the same TCP port the game's Online mode and HTTP |

```
cargo test --manifest-path rust/Cargo.toml
cargo run --manifest-path rust/Cargo.toml -- --ticket-secret-file lobby.secret --db opensmashmp.db
```

`--help` lists the options. Only signed-in players can join (see [below](#signed-in-players-only)). All traffic goes
through the server, so players never learn each other's address.

HTTP pages: `POST /match/played`, `GET /mastery/me`, `GET /mastery.json` and `GET /status.json`. The results are in four
tables, described in `rust/rules/src/results.rs`: `matches`, `results` (one row for each player of a match), `totals`
and `accounts`. Three more, in `rust/rules/src/online.rs`, are the Online mode's: `players` (the number the game knows an
account by), `powers` (each fighter's GSP, as the game works it out) and `conduct` (when the game held idling or
unsporting behaviour against a player).

What the Python server has and this one does not:

- The Online mode's ratings and its GSP leaderboard.
- Direct connections between players, on purpose.
- Protocol SU, for ssbu-recomp's games: it has no place for a ticket.
- The ban list. Bans are to come from the accounts service.

### The game's own Online mode

Quickplay and Battle Arenas run on the NEX server of
[NobodyPlaysLonelyNow](https://github.com/InfinityMP/NobodyPlaysLonelyNow), which signs players in, matches them and keeps
their rooms. What is Smash's own is here: `rust/server/src/online.rs` (the game's streams, and who may play),
`rust/server/src/services.rs` (the calls only Smash makes) and `rust/lobby/src/online.rs` (the NAT check, and the packets
between players of one match).

An arena's game puts its password in what it says of the arena. This server blanks it in what players who are not in the
arena are sent.

`tools/nex/against.py` tries all this on a running server, with the reference's simulated players. Its header says how to
run it.

### Signing in with an Infinity account

With `--signin-bind 127.0.0.1:39422 --audience https://<this server>`, the server signs players in itself:
`POST /signin/v1/ticket` with `Authorization: Bearer <identity token>` answers `{"ticket", "expires", "name"}`, a lobby
ticket for the token's account under its gamertag (`--ticket-minutes`, 10 by default). The token must be addressed to
this server and signed by the Identity Provider (`--identity`, `https://id.infinitymp.dev` by default). A player is kept
under their account id, not their gamertag. Requests are limited per account and per address.

The Infinity SDK checks the token, and every 30 seconds asks the Identity Provider about the players who are here. Those
it says may not play any more (banned, account deleted) are put out of the lobby, and the tickets they still hold are
refused until they sign in again. Nobody is put out when it can't be reached, or when it says that nearly everybody is
gone at once. The provider's public keys are kept beside the server's own key (`beholder.key.network`), so players can
sign in to a server that starts while the provider is down.

That listener takes identity tokens, so it only listens on this machine: an HTTPS front sends it the requests, and its
`CF-Connecting-IP` (or `X-Forwarded-For`) names the caller. The lobby's public port does not answer there. The ticket
secret is used only by this server, and never leaves it.

### Flooding

Every Infinity game has the same rule for a player who floods its server. Each call a player makes counts in one bucket
of 300 that refills at 10 calls a second. That covers the lobby's requests, HTTP and sign-in; before sign-in, calls count
by address. A game's own calls are 1 to 5 a second. A player whose bucket stays empty for 30 seconds is flooding, and the
episode ends once the bucket is back above 150.

Not counted:
- The game traffic the relay carries.
- A datagram that does not prove its sender. A UDP address can be made up, and nobody must get someone else timed out.
- Calls from this machine.

The game's Online mode has its own bucket in NobodyPlaysLonelyNow's NEX server.

`--flood` says what is done. It defaults to `NEX_FLOOD`'s value, which the Online mode reads too, and else to `watch`.
- `watch` only logs: `flooding (watch only): would kick`, then `flooding ended`. Each line carries the player id,
  gamertag, address, seconds, calls, rate and busiest methods.
- `enforce` refuses the calls over the budget. A player still flooding after 30 seconds is kicked (`flooding: kicked`):
  out of the lobby, its rooms and its Online streams, with a message that says why and for how long. They are then timed
  out from the lobby, HTTP and sign-in: 10 minutes for the first strike, 1 hour for the second, and 24 hours from the
  third on, for staff to review. Strikes count within 24 hours and are kept in memory only.
- `off` does nothing.

### What the Infinity portal reads

With `--portal-token-file FILE` (and `--signin-bind`), the sign-in listener also answers the Infinity portal, which
puts it in Infinity Launcher: SmashMP's Rooms tab and its players' cards. SmashMP stays off the portal's website.
Only the portal gets an answer: a request must carry the official seats' stats token (`Authorization: Bearer`) and no
`CF-Connecting-IP`, which the HTTPS front sets on every request but the portal's. Anything else gets 404.

- `GET /seat/v1/lobbies`: what is being played, by gamertag. `{"at", "players": {"online", "inLobbies",
  "searching"}, "lobbies": [{"kind", "state", "capacity", "players": [{"name", "players": 1}]}], "idle": [{"name",
  "searching"}]}`, with 60 lobbies and 32 players each at most. `kind` is `arena` (one a player opened in Battle
  Arenas), `quickplay` (a Quickplay match) or `room` (a Local Wireless room played online); `state` is `waiting` (it
  takes players) or `playing`.
- `GET /seat/v1/players/GAMERTAG`: a player's card. `{"at", "name", "points", "games", "wins", "place", "of",
  "fighters": [{"fighter", "fighterName", "points", "games", "wins", "place", "of"}]}`: their mastery points, games and wins in all
  and with each fighter, the best first, and their place among the players with points (in all, and with that
  fighter; 0: none yet). 404 for a gamertag nobody played as.
- `GET /seat/v1/fights?after=ID`: fights, for the Infinity Discord bot's pictures. `{"run", "next", "events": [{"id",
  "fight", "at", "type", "kind", "players", "seconds"}]}`, oldest first, 100 at most an answer, from the last 500 kept
  in memory. `type` `started` comes once a fight is under way (both games talk through the relay; a pairing that falls
  through never does), with each player's `name` and `slot`; `ended` once both games' reports settle it (or one did and
  the server saw the other drop), with each player's `fighter`, `fighterName`, `stocks`, `place`, `won` and `quit`.
  `fight` ties the two. Only fights of two are settled, so a 3 or 4 player arena gets no `ended`. `run` changes when
  the server restarts (the ids start again): ask again from 0. Nothing with fewer than two named players.

No room id, room code, account id or address is in any of them.

### Listing at a Beholder

With `--beholder https://<beholder> --endpoint https://<this server>`, the server announces itself as game
`opensmashmp` every 30 seconds, signed with its own key (`--beholder-key`, made beside the results the first time). With
sign-in on, `--endpoint` and `--audience` are the same URL. The
listing's id is logged at start. The announcement carries the players in the lobby and, in `meta`: `rooms` (the rooms
open: Local Wireless rooms played online and every Battle Arena, from the moment it opens), `arenas` (those arenas),
`searching` (the players looking for a Quickplay match), `playing` and `lobbyPort` (the UDP and TCP port the game plays
on, at the host of `--endpoint`). The Infinity Discord bot posts in the game's channel when these go from none to some.
`--name`, `--region` and `--capacity` say the rest.

## The reference (Python)

| Path | What it is |
| --- | --- |
| `tools/ssbu_relay.py` | The lobby and relay: rooms, matchmaking, rollback messages. Its header documents the protocol |
| `tools/ssbu_online_lobby.py` | The same lobby with the game server for the game's own Online mode, and its HTTP pages |
| `tools/nex/` | That game server: logins, matchmaking, Battle Arenas, ratings, leaderboard, mastery points |
| `tools/discord_status_bot.py` | A Discord bot that shows the players online |
| `tools/deploy/` | OpenSmash's own deployment scripts, kept for reference |
| `tests/`, `tools/nex/test_*.py` | Tests with simulated players; no game needed |

The scripts in `tools/deploy/` name OpenSmash's servers and repository. Do not run them as they are.

### Running it

OpenSmashMP does not run this server; it is here to compare with. Python 3.8 or later, with no other packages.

```
python tools/ssbu_online_lobby.py --port 39421 --state state
```

Players reach it on that port over both UDP and TCP. `--help` lists the options.

`--nex-record FILE` writes every call the game makes to the game server, and every answer, to a file, without the
players' sign-in tokens. It is how the Rust game server is checked against this one.

### Signed-in players only

By default anyone can join. With a secret shared with whoever runs the accounts, only players holding a *lobby ticket*
signed with it can:

```
python tools/ssbu_online_lobby.py --port 39421 --state state --relay-only --min-client-level 1 --ticket-secret-file lobby.secret
```

- `--ticket-secret-file` takes a file with the secret, 16 bytes or more. The server does not start if it is missing or
  too short. Each account can be in one game at a time, under the name in its ticket.
- `--relay-only` sends all traffic through the server, so players never learn each other's address.
- `--min-client-level` refuses older games. OpenSmash sends a level from 0.5.0 on.

The ticket format is described in `tools/ssbu_relay.py` ("Lobby tickets"). Joining is not encrypted, so tickets should
last minutes and the secret should be used for nothing else.

OpenSmash 0.5.0 sends its ticket to the server it treats as official. These variables point it at another one:

```
SSBU_OFFICIAL_LOBBY=host:39421
SSBU_NET_RELAY=host:39421
SSBU_ONLINE_TICKET_FILE=path to the ticket
```

On such a server a player is the account in their ticket: in the game server, in the leaderboard and in match results.

### Mastery points

With tickets on, accounts earn points with each fighter they play. The game reports how a match ended; the server works
out the points, by the rules OpenSmash's client shows on its results screen:

| | Points |
| --- | --- |
| Playing the match | 50 |
| Winning it | 50, and 10 for each stock left (30 at most) |
| Losing it | 10 for each stock taken (20 at most) |
| The opponent left | A win, if this server saw them drop; 50 if not. Nothing for the player who left |
| First win of the day with a fighter | 50 |

Only Quickplay and Battle Arena matches of two players that last a minute or more count, stock or timed. Both games must
report the same result, each with its own account's ticket. A player who quits sends no report, so the one who stayed
wins on their own report alone, when their game says the other left and this server saw that player's connection drop
within 5 minutes of it. A match earns nothing when the game held either player idle during it. The same two accounts
earn points together in 5 matches a day, an account earns 2000 points a day at most, and two players at one internet
address earn none. Days are UTC.

- `GET /mastery/me`, with the ticket in `X-OpenSmash-Ticket`: the account's points, games and wins by fighter.
- `GET /mastery.json`: the accounts with the most points, in all and by fighter. It shows names, never account ids.

Tests:

```
python -m unittest discover -s tests
cd tools
python -m nex.selftest
```

## License

GNU General Public License, version 3 or (at your option) any later version: **GPL-3.0-or-later**, the license of
OpenSmash-Ultimate. [`LICENSE`](LICENSE) holds its text. Copyright stays with the authors of each commit.

The Rust program `opensmashmp` also contains NobodyPlaysLonelyNow's NEX server, which is under the GNU **Affero** General
Public License, version 3 or later, with
[additional terms](https://github.com/InfinityMP/NobodyPlaysLonelyNow/blob/main/ADDITIONAL-TERMS.md). The program as a whole
is therefore used under the AGPL: whoever runs it for others must offer them its source.

> Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow

This repository has no game code, game files or keys. *Super Smash Bros. Ultimate* and related names belong to their
respective owners. OpenSmashMP is not affiliated with or endorsed by Nintendo.
