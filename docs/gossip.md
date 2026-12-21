# Gossip: Kestrels talking to each other

Kestrels that share a fleet key exchange what each has learned: opponent profiles, the models they have installed,
their health and results, finished hands for calibration, and ideas. Every Kestrel ends up with the fleet's
knowledge, without a central server.

## What is shared, and what never is

| Kind | Key | What it holds | Kept |
|---|---|---|---|
| `health` | `health` | version, address, tables, playing, installed models, uptime | the latest per Kestrel |
| `profile` | `<platform>/<player>` | an opponent's counts (VPIP, raises, 3-bets, c-bet folds, aggression, showdowns, shown hands) as this Kestrel saw them | the latest per Kestrel and player |
| `model` | the model's name | name, version, sha256 of its `model.json`, size | the latest per Kestrel and model |
| `calibration` | the platform | one finished hand: players, public actions, cards shown at showdown, board | up to 100,000 per Kestrel |
| `idea` | a random id | title, text, tags, author | up to 100,000 per Kestrel |
| `claim` | `<platform>/<table>` | which real table a Kestrel is sitting, and the seat (de-confliction, below) | the latest per Kestrel and table, for 90 s |
| `decision` | `<model>/<version>/<bucket>` | one of this Kestrel's **own** decisions as a training signal: legal options, the chosen action, the model's EV/mix, think/act times, realized outcome — an opaque spot bucket, never cards and never an opponent | up to 100,000 per Kestrel |
| `population` | `<site>/<stake>/<format>/<pool>` | pooled tendencies for a **coarse** player pool (the same counts as `profile`), never a single live opponent | the latest per Kestrel and bucket |
| `range_set` | `<bucket>@<version>` | a versioned range-calibration set for a population bucket (aggregate per-combo weights), pooled fleet-wide | the latest per Kestrel and bucket@version |
| `selfplay` | `<platform>/<table>` | a **full-information** self-play hand — every seat's hole cards, actions, board, per-seat model — emitted **only** when every seat is a proven Kestrel (below) | up to 100,000 per Kestrel |

**Never shared: cards that were not shown at a table that seats anyone but Kestrels, hands in play against a human, or
opponents' decisions.** Two Kestrels at the same live table that told each other their cards would be colluding, which
cheats the other players. So:

- every record is made after its hand has finished, from what every player at the table saw: the public actions and
  the cards the platform showed at showdown;
- each kind is a fixed set of typed fields, checked on the way in and on the way out. A hole card outside `shown`
  cannot even be written down, and there is no kind for a hand in play.

Profiles from several Kestrels are added together. Two Kestrels at the same table both count that table's hands, so
the fleet's sample size for such a player is overstated; the rates are not biased by it.

A `decision` record is a Kestrel sharing its **own** play, not an opponent's: the spot as an opaque abstraction
bucket (never the cards, never a seat), the legal options, the action it chose, the model's EV and mix over those
options, how long it thought and acted, and the realized outcome. It feeds model training and routes the solver at
the spots the net is unsure about. It is our own play, so there is no fairness constraint on it.

## De-confliction: never two Kestrels at one table

Pooling what the fleet has learned about a population is only safe if no two Kestrels ever sit the **same live
table** — that would be collusion against the other players. The `claim` record makes that impossible by
construction: a Kestrel announces the table it is sitting (`platform/table`) and its seat, and before taking a seat
it checks the fleet for a claim on that table. A claim is short-lived — it counts only for 90 seconds unless
refreshed, and a Kestrel releases it on leaving — so a crashed node frees its table quickly. A claim holds no cards
and no hand state: it exists only to keep Kestrels **off** each other's tables, the opposite of collusion.

The race-safe seat handshake (announce, re-check, and the lower node id wins a tie) is run at the seat path before a
buy-in. The gossip layer provides it as one enforced call, `seat_table`: it claims the table, lets the fleet settle,
re-checks, and either returns `Won` (this Kestrel holds the table) or releases its claim and returns `Taken` (another
Kestrel has it). Routing every seat decision through `seat_table` — not the bare pre-seat check — is what makes
co-seating impossible, not merely detectable. A claim whose scan window overflows, or whose timestamp is ahead of the
receiver's clock, fails **closed** (the table is treated as occupied) and a future-dated claim ages out from when it
was received, never later.

## Pooling what the fleet has learned (population, ranges)

With co-seating ruled out, two Kestrels never watch the same live table, so their observations never double-count and
can be pooled. A `population` record is a Kestrel's cumulative tendency counts for a **coarse** pool bucket
(`site/stake/format/pool`) — coarse enough that the bucket is never one identifiable live seat. The counts are a
grow-only counter: the fleet value for a bucket is the **sum** over Kestrels, each weighted at read time by
`exp(-age / 30 days)` so a Kestrel that goes quiet fades on its own, with no coordinator. A `range_set` pools range
calibration the same way: each Kestrel publishes a versioned set per bucket, and the fleet's current calibration is
the decayed-weighted mean of the highest version anyone has published, so a fresh Kestrel inherits it. Neither kind
holds a card or a per-opponent id.

## Self-play: full information only when every seat is a Kestrel

When **every** seat at a table is a Kestrel, nobody is cheated, so the fairness constraint does not apply and the
whole hand can be shared as a labelled training corpus — all hole cards, every action, the board, each seat's model —
as a `selfplay` record. This is the one place hole cards that were never shown are written down, and it is gated hard:

- a `selfplay` body can be built **only** by `publish_selfplay`, which demands an `AllKestrelProof`;
- that proof can be minted **only** by `prove_all_kestrel`, which succeeds only when every seat resolves to a fleet
  Kestrel that both holds a fresh `claim` on this exact table and seat **and** answers a fresh signed seat-challenge
  (a nonce over the table id and seat, signed by its pinned key) — proving it is the live occupant, not a name
  coincidence;
- the generic publish path refuses the `selfplay` kind outright.

So nothing can emit a `selfplay` record on a table that seats a human: the full-information path is, by type, reachable
only from a table the Kestrel can prove is all-Kestrel. (Consuming self-play and population data for training — deciding
whose records to trust, via the `model` sha256 attestation and a poisoning-resistant merge — is the training pipeline's
job, outside this repo.)

## Running a fleet

`kestreld gossip key FILE` makes a key file readable by its owner only (as the access token is). Copy that file to
every Kestrel in the fleet, and start each with:

```sh
kestreld serve --gossip-key FILE --gossip-listen 0.0.0.0:8795 --gossip-peers other-host:8795 \
    [--gossip-advertise this-host:8795]
```

- `--gossip-listen`: where gossip listens (UDP). Without it a Kestrel only dials out; records still flow both ways.
- `--gossip-peers`: the Kestrels to start from, comma-separated. Others are learnt from their health records.
- `--gossip-peers-file`: more of them in a file, one `host:port` a line, `#` starting a comment. Kestrel reads it
  again every interval (30 s), so a peer added to it is dialled without a restart; one taken out is no longer
  dialled, though a connection already made stays until it drops. The file must be readable when Kestrel starts.
- `--gossip-advertise`: this Kestrel's address as the others reach it (default: the listen address, unless that is
  `0.0.0.0`).
- `--gossip-db`: where the records are kept (default `gossip.db` beside the database, or in `--out` with `--db off`).

## The wire

Gossip is a binary protocol over QUIC (UDP), framed as Bitcoin frames its messages: every message is a 24-byte header
(the magic `KSTR`, a command of up to 12 ASCII bytes padded with zeros, the payload's length, little-endian, and the
first 4 bytes of the payload's double SHA-256) and a payload in postcard, a compact binary encoding of typed fields.
Cards are a byte each. A calibration hand is under half its size in JSON.

One connection per peer carries three kinds of stream:

| Stream | Messages | Why its own |
|---|---|---|
| control (bidirectional, opened by the dialler) | `version`, `verack`, `digest`, `records` | in order, both ways |
| events (one each way) | `live` | a long sync never holds up a live event |
| one per model download | `getmodel`, then `model` and the package's bytes | a download never holds up records |

QUIC brings TLS 1.3 encryption, connection set-up in one round trip, streams that do not block each other, and
keep-alives (every 10 s; a peer silent for 60 s is dropped).

## Joining: version and verack

The dialler opens the control stream and sends `version`: the protocol version, its node id, its Ed25519 public key,
its advertised address, a MAC under the fleet key, and a signature under its node key. The other side checks it and
answers with its own `version` and a `verack`; the dialler checks that and sends `verack`. Both the MAC and the
signature cover the TLS session's exporter secret and who is speaking (dialler or answerer), so:

- without the fleet key, no handshake passes;
- a node id must be proven by the key it is the hash of;
- a handshake cannot be replayed into another connection, or relayed by a machine in the middle: that machine would
  hold two TLS sessions with two different exporter secrets.

That is why the TLS certificates are throwaway and not checked against an authority: who a peer is comes from the
handshake, bound to the TLS session, and the TLS handshake's own signature is still checked.

## Identity and signatures

Each Kestrel has its own Ed25519 key, made on first start beside its gossip database (`gossip.db.node-key`, readable by
its owner only). Its node id is the first 16 bytes of the SHA-256 of the public key, and the first key seen for each
id is pinned: a record or a handshake under that id with another key is refused. Every record carries its author's
public key and a signature over all its fields, so a member holding the fleet key can say what it likes about itself,
but cannot speak for another Kestrel, and a record relayed through several Kestrels arrives as its author signed it.
Losing the node key file gives the Kestrel a new id; its old records stay under the old one.

What a member can still do is name an address in its own health record, which the others will dial (QUIC only, with
this handshake): give the fleet key only to Kestrels you run, and treat it like the access token.

## Event-driven sync

Each Kestrel numbers its own records 1, 2, 3, ... (`seq`). Its *digest* is, for every Kestrel it has heard from, the
highest number it holds.

- **Push.** A new record goes out at once, in a `records` message, to every connected peer, and each relays the ones
  new to it to its own peers, as Bitcoin relays transactions. A pushed record is kept only if it follows straight on
  from what the receiver holds from its author (`seq` one more); otherwise it would hide the ones between, so it is
  dropped and the next digest fetches them in order. Across the lab's loopback a record reaches a Kestrel two hops
  away in milliseconds (the test allows 500 ms).
- **Anti-entropy.** On connecting, and every 30 seconds (with jitter), each side sends its digest; the other answers
  with what it lacks, oldest first for each Kestrel, up to 5,000 records in messages of up to 500.
- **Live events.** `POST /v1/gossip/live {"topic", "data"}` sends an event to the whole fleet: signed by its author,
  delivered once to every Kestrel (by its id), relayed up to six hops, never stored.

Everything gossip does goes into the Kestrel's own event stream (`GET /v1/events`, the WebSocket's `subscribe`) as
`{"type": "gossip", "event": ...}`: `record` (kind, key, origin), `peer` (up or down) and `live` (topic, data).

A record replaces an older one with the same Kestrel, kind and key (except calibration and ideas, which are kept).
A Kestrel publishes its health every minute, profiles that changed every minute, and its installed models every five
minutes; a calibration hand when the hand ends; an idea when it is posted.

## Models

A model record names an installed model (one with `model.json`, from `kestreld models install`). Installing a
peer's model is never automatic: `POST /v1/gossip/models/install {"origin": ..., "name": ...}` downloads it from that
Kestrel on a stream of its own, checks every file against its `model.json` as a local install does, and checks that
`model.json` matches the sha256 the record announced.

## The API (local, with the usual access rules)

| Route | What |
|---|---|
| `GET /v1/fleet` | this Kestrel's id and address, its peers (address, round trip, since), dial errors, every Kestrel's latest health |
| `GET /v1/gossip/profiles?platform=P[&player=U]` | opponent profiles merged over the fleet |
| `GET /v1/gossip/models` | models announced by the fleet |
| `POST /v1/gossip/models/install` | install one (above) |
| `GET /v1/gossip/calibration?platform=P[&limit=N][&ranges=0.2]` | finished hands, for calibrating hand reading; with `ranges` (0.1 or 0.2), each player's calibrated range too (at most 200 hands) |
| `GET /v1/gossip/ideas[?limit=N]`, `POST /v1/gossip/ideas {"title", "text", "tags", "by"}` | ideas, newest first |
| `POST /v1/gossip/live {"topic", "data"}` | a live event to the whole fleet |
