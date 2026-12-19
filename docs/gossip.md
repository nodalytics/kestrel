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

**Never shared: cards that were not shown, hands in play, or decisions.** Two Kestrels at the same table that told
each other their cards would be colluding, which cheats the other players. So:

- every record is made after its hand has finished, from what every player at the table saw: the public actions and
  the cards the platform showed at showdown;
- each kind has a fixed set of fields, checked on the way in and on the way out. There is no field for a hole card
  outside `shown`, and no kind for a hand in play.

Profiles from several Kestrels are added together. Two Kestrels at the same table both count that table's hands, so
the fleet's sample size for such a player is overstated; the rates are not biased by it.

## Membership: a fleet key

`kestreld gossip key FILE` makes a key file readable by its owner only (as the access token is). Copy that file to
every Kestrel in the fleet, and start each with:

```sh
kestreld serve --gossip-key FILE --gossip-peers http://other-host:8790 [--gossip-advertise http://this-host:8790]
```

- `--gossip-peers`: the Kestrels to start from, comma-separated. Others are learnt from their health records.
- `--gossip-advertise`: this Kestrel's own address, as the others reach it. Without it, others never call this one,
  but it still calls them, and records still flow both ways.
- `--gossip-db`: where the records are kept (default `gossip.db` beside the database, or in `--out` with `--db off`).

Every request and every answer is signed with HMAC-SHA256 over the method, the path, a timestamp, a nonce and the
body. A request more than five minutes off, or with a nonce already used, is refused, so a captured request cannot be
replayed. Anyone without the key is refused.

Each Kestrel also has its own Ed25519 key, made on first start beside its gossip database (`gossip.db.node-key`,
readable by its owner only), and its node id is the first 8 bytes of the SHA-256 of the public key. Every record
carries that public key and a signature over all its fields, the body as the exact text signed. A receiver refuses a
record whose key does not hash to its origin, whose signature fails, or whose body holds a field its kind does not
have. So a member holding the fleet key can say what it likes about itself, but cannot speak for another Kestrel, and
a record passed on through several Kestrels arrives as its author signed it. Losing the node key file gives the
Kestrel a new id; its old records stay under the old one.

What a member can still do is name an address in its own health record, which the others will call: give the fleet
key only to Kestrels you run, and treat it like the access token. A record's number may run at most a million ahead
of the last one held from its Kestrel.

The signature proves who sent a message, not that nobody read it. Across the internet, run gossip over HTTPS (a
proxy) or an SSH tunnel.

## The protocol

Each Kestrel numbers its own records 1, 2, 3, ... (`seq`). Its *digest* is, for every Kestrel it has heard from, the
highest number it holds. Every 30 seconds (with jitter) a Kestrel picks a peer at random and:

1. sends its digest (`POST /v1/gossip/peer/sync`); the peer answers with its own digest and up to 500 records the
   caller lacks, oldest first for each Kestrel, so what the caller holds stays without gaps;
2. sends up to 500 records the peer lacks (`POST /v1/gossip/peer/push`).

A record replaces an older one with the same Kestrel, kind and key (except calibration and ideas, which are kept).
A Kestrel publishes its health every minute, profiles that changed every minute, and its installed models every five
minutes; a calibration hand when the hand ends; an idea when it is posted.

## Models

A model record names an installed model (one with `model.json`, from `kestreld models install`). Installing a
peer's model is never automatic: `POST /v1/gossip/models/install {"origin": ..., "name": ...}` downloads it from that
Kestrel (`GET /v1/gossip/peer/model/<name>`, signed), checks every file against its `model.json` as a local install
does, and checks that `model.json` matches the sha256 the record announced.

## The API (local, with the usual access rules)

| Route | What |
|---|---|
| `GET /v1/fleet` | this Kestrel's id, its peers (last contact, last error) and every Kestrel's latest health |
| `GET /v1/gossip/profiles?platform=P[&player=U]` | opponent profiles merged over the fleet |
| `GET /v1/gossip/models` | models announced by the fleet |
| `POST /v1/gossip/models/install` | install one (above) |
| `GET /v1/gossip/calibration?platform=P[&limit=N]` | finished hands, for calibrating hand reading |
| `GET /v1/gossip/ideas[?limit=N]`, `POST /v1/gossip/ideas {"title", "text", "tags", "by"}` | ideas, newest first |
