# Your own models in Kestrel: train, export, package, install

Kestrel plays 9-max hold'em with a neural network: the policy and value network trained by
research's `scripts/ninemax_selfplay.py`. Kestrel runs it in its own C++ code, without Python or PyTorch, so a model you
bring has to be a network of that family, saved in Kestrel's format. The training, export, gate and package steps run in the private kestrel-research repository; paths such as `scripts/` and `pipeline/` below are in that repository, and the install steps run here. This guide covers the whole route:

```
train (ninemax_selfplay.py)  →  export (ninemax_export.py)  →  gate (model_pipeline.py gate)
      →  package (model_pipeline.py package)  →  install (kestreld models install, or the desktop app)
```

Two shortcuts exist. To try a model on your own computer you can stop after the export and point Kestrel at the
folder (see "A folder, no package" below). To share it, package it: a package carries the checksums Kestrel checks
when it installs.

## 1. What Kestrel can run

Kestrel's network loader (`core/src/net.cpp`) runs three network types, the trainer's `--arch` choices, and
rejects any tensor it does not know with `unexpected tensor`:

| `--arch` | What it is | Its own tensors |
|---|---|---|
| `mlp` (the released models) | every input in one vector, into the trunk | none |
| `sets` | Deep Sets: each other seat's inputs, with its position relative to you, through one shared network (Linear, GELU, Linear, GELU), pooled by sum and max, so what is learnt about one seat holds for all | `tok.0`, `tok.2` |
| `attn` | a small transformer (pre-norm layers, 4 heads, ReLU feed-forward) reads the history inputs as tokens; the mean over the valid tokens and your own seat's token replace them | `ctx_ev`, `ctx_seat`, `ctx_pos`, `ctx_enc.layers.K.*`, `ctx_norm` |

All three share the trunk:

| Tensor | What it is |
|---|---|
| `emb.0` to `emb.3` | card embeddings: the 169 pre-flop classes, then the flop, turn and river buckets |
| `inp` | the input layer: the features, the four embeddings and one more input |
| `blocks.K.0`, `blocks.K.1`, `blocks.K.3` | residual blocks: LayerNorm, Linear, GELU, Linear (any number of blocks) |
| `norm`, `pi`, `v` | the final LayerNorm, the action logits and the value |
| `sz_h`, `sz_z`, `sz_out.1`, `sz_out.3` | only for a size-head network (`--size-head`, arch `mlp`) |

A belief head (`belief.*`, trained with `--belief-weight`) is a training-only output; Kestrel skips it.

**The inputs Kestrel builds:**
- the standard features, plus the stack, tournament and bounty inputs of each game mode;
- the seat angles (`--seat-angles`);
- the texture inputs (`--texture`): the betting so far per street (full raises, calls, checks) and seven numbers
  about the board each street shows. Kestrel keeps the board on the table (`Table::board`), set by whoever deals or
  replays the hand: practice tables, the advice endpoint (the request's `board`) and search (each sampled deal's
  cards);
- the history inputs (`--history N`): the hand's last N actions and every seat as tokens. Kestrel keeps the same
  action log as the trainer (`Table::ev`, at most 64 actions a hand). An `mlp` network can read them flat; `attn`
  needs them.

`sets` reads the standard layout only (no seat angles or history), as in the trainer.

**What you can change:**
- the width (`hidden`, 512 in the released models), the number of blocks (4), the embedding size (32), the seat
  network's width and the transformer's width and depth, all set by the tensor shapes;
- the bet menu, ante, open-limping, players, stack depths, bounty;
- rake, for cash games (`--rake 0.05 --rake-cap 3`: 5% of every pot that sees a flop, at most 3 big blinds), which
  both engines take from the winners;
- the training: the recipe, the opponent pool, how long it trains, the starting checkpoint.

`net.json` records the game settings, the network type (`arch`), the history length and the attention heads, and
Kestrel plays by them.

**What Kestrel cannot run:**
- any other kind of model, such as a sequence model over whole hands (the foundation model in
  research's `docs/2026-11-27-poker-foundation-model.md` predicts how people act but does not choose actions, so it
  is not a player), or an external bot.

**The features are fixed.** `features()` in `net.cpp` rebuilds the trainer's feature vector, and refuses to run if its
length differs from the network's `nfeat`. A new input feature has to be added in both places.

## 2. Train

Everything below runs from the research repository's `research/` folder, on a machine with an NVIDIA GPU. The released models trained for 2 to 6 hours
on one GPU.

**Prerequisites:**
- Python with PyTorch (the `.venv-gpu` environment).
- The card abstraction and its library, built once:
  ```
  cd blueprint && make -j && ./check 300 && ./abstraction out 200
  ```
  This gives `blueprint/out/` and the `libbpN.so` libraries (see `blueprint/README.md`).
- Train with the same `--lib` and `--abs` the starting model used: the network's bucket embeddings mean nothing
  under a different abstraction. The released models use `--lib blueprint/libbp7.so --abs blueprint/out`.

**Write a recipe**, a YAML file. Start from `pipeline/recipes/mtt9-nm51.yaml`, the recipe of the current default model (nm51):
- `name`, `game` (`9max-mtt` for tournaments) and `about` (one line, shown when the model is published);
- `init`: a checkpoint to start from. Fine-tuning a released model is far cheaper than starting fresh; any
  `models/ninemax/<name>/avg_fp16.pt` works;
- `train`: the trainer's flags, without the dashes. Common ones:
  - `minutes`, the training time;
  - `menu`, the bet sizes;
  - `pool`, the rule opponents to train against;
  - `kl` and `entropy`, which control how far it moves from its start;
  - `tourney`, `ante`, `no-open-limp` and `depths`, the game.

  `python scripts/ninemax_selfplay.py --help` lists every flag;
- `gates`: the thresholds the model must pass in step 4;
- `play_rules` (optional): `pro` ships the model with the pro's rule set (Kestrel's README, "The pro's rule set";
  `pipeline/recipes/mtt9-nm51-pro.yaml`); without it, the standard rules;
- `mined_rules` (optional): a rule file from research's rule miner (`scripts/rule_mine.py`, `{"rules": [...]}`); its
  rules ship in `net.json` and Kestrel plays by them after the rule set above (Kestrel's README, "Mined rules");
- `family` (optional): `pro` for the pro models. A family keeps its own champion (`champions` in
  `models/manifest.json`, `9max-mtt-pro`) and its own gate: `sense_skip` and `pushfold_skip` leave out the checks
  its rules decide, and `compliance_min` requires the network to play the rules by itself.

**Start training:**

```
PYTHONPATH=scripts .venv-gpu/bin/python scripts/model_pipeline.py train pipeline/recipes/my.yaml \
    --run blueprint/my1 --gpu 0
```

It runs detached and writes to `blueprint/my1/`:
- `checkpoint.pt`, the latest checkpoint;
- `avg_<h>h.pt` snapshots;
- `config.json`, the game and the network's shape;
- `stdout.log`, with an evaluation every `eval-minutes`;
- `pipeline.yaml`, a copy of the recipe, so the model can be trained again exactly.

**Or call the trainer directly** for experiments:
`scripts/ninemax_selfplay.py blueprint/my1 --init ... --minutes 120 ...`. Without the pipeline there is no
`pipeline.yaml`, so give `--recipe` to the gate and package steps.

**How a model is judged worth keeping** (what this project does before making a model the default) is in
research's `pipeline/README.md`: a pre-registered run, checks against the champion and against a set of opponent styles,
and a fresh exploiter. The gates in step 4 are the minimum before a package is made, not proof that a model is better.

## 3. Export

Export the playing weights in half precision:

```
PYTHONPATH=scripts .venv-gpu/bin/python scripts/ninemax_export.py blueprint/my1 --name my1 --note "what it is"
PYTHONPATH=scripts .venv-gpu/bin/python scripts/advisor_vectors.py models/ninemax/my1/avg_fp16.pt
```

The first command writes `models/ninemax/my1/avg_fp16.pt` (the moving-average network, about 4.5 MB) and
`config.json`, and records the model in `models/manifest.json`.

The second command adds the two files Kestrel reads:
- `net.bin`: every tensor in order, as float16 little-endian;
- `net.json`: the tensors' names and shapes, the game settings, the bucket counts and the 169 pre-flop strengths.

It also writes `tests/data/vectors_my1.json`: whole hands with the features, logits and values the C++ code must
reproduce.

## 4. Gate: check it plays and that Kestrel reproduces it

```
PYTHONPATH=scripts .venv-gpu/bin/python scripts/model_pipeline.py gate blueprint/my1 --snapshot avg_6h.pt
```

It runs five gates and writes `results/models/my1_gate.json`:

1. **Poker sense:** opening widths, premiums raised, trash folded, short-stack and big-blind play. The recipe sets how
   many must be in their bands.
2. **Premium hands** are always raised first in.
3. **Push/fold:** agreement with the ICM push/fold chart at 10bb (chip EV).
4. **The champion:** a duplicate 1-vs-8 match against the champion in `models/manifest.json`. The new model's interval
   may not end below −`champion_margin` bb/100.
5. **Kestrel's self-test:** the C++ build loads the half-precision network and must match the Python features,
   logits and values on the test vectors. This gate fails for an architecture Kestrel cannot run (step 1). It needs a
   Kestrel build: `--kestrel` points at one, default `~/kestrel`.

You can run the self-test alone on an exported model:

```
build/kestrel_selftest --vectors tests/data --nine-max tests/data/vectors_my1.json \
    --model models/ninemax/my1 --pack pack
```

## 5. Package

```
PYTHONPATH=scripts .venv-gpu/bin/python scripts/model_pipeline.py package blueprint/my1 --name my1 --version 1 \
    --snapshot avg_6h.pt
```

It refuses unless the gate passed (`--force` overrides; use it only for private tests). It writes
`dist/models/my1-1.tar.gz` and `my1-1.tar.gz.sha256`. The archive holds one folder, `my1/`, with:
- `avg_fp16.pt` and `config.json`;
- `net.bin` and `net.json`, what Kestrel plays;
- `vectors_my1.json`;
- `model.json`, the manifest: `format`, `name`, `version`, `game`, `players`, `about`, how it was trained (run,
  snapshot, hands, the full recipe), the gate results, and `files`, the sha256 of every file in the folder.

**The rules Kestrel enforces on a package:**
- The `.sha256` file must sit beside the archive and match it.
- The archive must hold exactly one folder, with a `model.json` that lists its files.
- Every listed file must be present, with a plain name (no `/`, no `..`), and match its sha256.
- The name must start with a letter or digit, use only `A-Z a-z 0-9 . _ -`, and be at most 64 characters.
- To appear as a 9-max table model, `players` must be 9 and the folder must hold `net.json`.

**If you build a package without the pipeline**, follow the same layout and write `model.json` yourself, with the
sha256 of every file. Then:

```
tar -czf my1-1.tar.gz my1/
sha256sum my1-1.tar.gz > my1-1.tar.gz.sha256
```

**To publish it** as a GitHub Release (needs `gh`):
`uv run python scripts/model_pipeline.py publish dist/models/my1-1.tar.gz`.

## 6. Install

**From the command line:**

```
kestreld models install my1-1.tar.gz          # checks the .sha256, unpacks, verifies every file, installs
kestreld models list                          # every installed model, verified or why not
kestreld models verify my1                    # re-checks one model's files
```

Models install into `~/.local/share/kestrel/models/<name>` (`$XDG_DATA_HOME/kestrel/models` if that is set); `--dir`
picks another folder. Installing a name that already exists replaces it.

**From the desktop app:** Models tab, then "Install a model package…". It runs the same command. If there is no
`.sha256`, it asks before installing.

**Choosing the model:**
- The new model appears in the Model box of a new table and in `GET /v1/engines`.
- Name it in `/v1/decide` (`"model": "my1"`) or with `kestreld play ... --model`.
- Kestrel uses it for new tables when it is the default model: Settings in the desktop app (`default_model` in
  `settings.json`), or `kestreld serve --default-model my1`.
- A package that fails verification (a file changed after install) is left out of the list.

**A folder, no package.** Kestrel also plays any folder holding a `net.json` (and `net.bin`) found in:
- its `--models` folder;
- `share/kestrel/models` next to the program;
- `share/kestrel/models/ninemax` next to the program.

So for a quick local test, `kestreld serve --models models/ninemax` lists `my1` straight after step 3. A
folder with a `model.json` that does not verify is skipped. A folder without one is trusted as it is, so use packages
for anything you share.

## Troubleshooting

| Message | Cause |
|---|---|
| `unexpected tensor ...` | the network is not the family Kestrel runs (step 1), or carries an extra head |
| `net.json: unknown arch ...` / `arch sets reads a feature layout it does not know` | an architecture or input mix Kestrel does not run (step 1) |
| `features: a texture network needs the board cards` | a tool that deals its own hands without setting `Table::board` (the search-check and search-match tools) |
| `features: N features, the network reads M` | the network was trained with inputs `net.cpp` does not build (`--history`, or a new feature), or `net.json`'s feature settings differ from the training run's |
| `net.json: input size mismatch` | `net.json` and `net.bin` disagree; export again |
| `net.bin is shorter/longer than net.json says` | a truncated or mixed-up `net.bin`; export again |
| `... does not match its .sha256` | the archive changed after packaging, or the wrong checksum file |
| `X does not match its sha256` / `missing X` | a file in the folder differs from `model.json`; package again, never edit an installed model |
| `bad model name` | the name breaks the naming rule in step 5 |
| model installed but not in the Model box | `players` is not 9, there is no `net.json`, or it does not verify (`kestreld models list` says why) |
