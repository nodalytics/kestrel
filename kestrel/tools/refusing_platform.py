"""A test platform that turns down some of Kestrel's moves, for comparing the refusal paths end to end (refused.jsonl,
check-then-fold, the WebSocket reject event): python refusing_platform.py --platform PLATFORM.py [--refuse F]
[--refuse-calls F] [--refuse-seed S] [the platform's own arguments]. PLATFORM.py is one of testplatform/*.py, run
unchanged except that a seeded fraction of bets and raises (--refuse) and of checks, calls and folds (--refuse-calls) is refused before it
reaches the table."""

import argparse
import asyncio
import importlib
import json
import random
import sys
from pathlib import Path


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--platform", required=True)
    ap.add_argument("--refuse", type=float, default=0.0)
    ap.add_argument("--refuse-calls", type=float, default=0.0)
    ap.add_argument("--refuse-seed", type=int, default=7)
    a, rest = ap.parse_known_args()
    path = Path(a.platform).resolve()
    sys.path.insert(0, str(path.parent))
    sys.argv = [str(path)] + rest
    m = importlib.import_module(path.stem)
    rng = random.Random(a.refuse_seed)

    def refused(action):
        big = action in ("raise", "allin", "all_in", "bet")
        return rng.random() < (a.refuse if big else a.refuse_calls)

    if hasattr(m, "Session"):  # a WebSocket platform: an action message answered with action_rejected
        on = m.Session.on

        async def on_refusing(self, msg):
            if msg.get("type") == "action" and self.t is not None and refused(msg.get("action", "")):
                code = "refused_for_test"
                return await self.ws.send(json.dumps({"type": "action_rejected", "code": code, "reason": code}))
            return await on(self, msg)

        m.Session.on = on_refusing
        asyncio.run(m.main())
        return
    handle = m.Platform.handle  # an HTTP platform: POST /act answered with an error

    def handle_refusing(self, method, path, q, body):
        if method == "POST" and path == "/act" and refused(str(body.get("action", ""))):
            return {"error": "refused for test"}
        return handle(self, method, path, q, body)

    m.Platform.handle = handle_refusing
    m.main()


if __name__ == "__main__":
    main()
