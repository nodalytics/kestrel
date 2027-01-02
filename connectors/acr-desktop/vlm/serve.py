#!/usr/bin/env python3
"""Resident VLM sidecar: holds Qwen3-VL-8B in memory and serves loopback /read, /ground, /health.

The Kestrel desktop connector (reader.source: vlm / control.source: vlm) is the only client.
Binds 127.0.0.1 by default. Start it with scripts/vlm-setup.sh. Prompts come from prompts/*.md,
per-table calibrations from calibration/*.json. /health reports ready:false while the model loads
so the connector fails closed instead of reading through an unready model.
"""
import os
import re
import sys
import hmac
import json
import argparse
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import vlm_core  # noqa: E402

STATE = {"vlm": None, "ready": False, "calib_dir": os.path.join(HERE, "calibration"),
         "token": os.environ.get("VLM_SIDECAR_TOKEN"), "model": None, "revision": None}
_CALIB = {}
_CALIB_RE = re.compile(r"[A-Za-z0-9_-]+\Z")


def safe_calib_path(calib_dir, ref):
    """Resolve a calibration ref to a .json inside calib_dir; reject names that escape it."""
    if not isinstance(ref, str) or not _CALIB_RE.match(ref):
        raise ValueError("bad calibration ref")
    base = os.path.realpath(calib_dir)
    p = os.path.realpath(os.path.join(base, ref + ".json"))
    if p != base and not p.startswith(base + os.sep):
        raise ValueError("calibration ref escapes calib_dir")
    return p


def host_allowed(host):
    """True only for a loopback Host header (defeats DNS-rebinding to this sidecar)."""
    if not host:
        return False
    h = host.strip().lower()
    if h.startswith("["):            # [::1] or [::1]:port
        h = h[1:].split("]")[0]
    elif h.count(":") == 1:          # host:port
        h = h.split(":")[0]
    return h in ("127.0.0.1", "localhost", "::1")


def post_gate(host, origin, content_type, token_header, token):
    """Return an HTTP error code to reject a POST, or None to allow it.
    Loopback Host only, no cross-origin, JSON body only, constant-time token match when configured.
    """
    if not host_allowed(host):
        return 403
    if origin:  # a same-process connector never sends Origin; a browser (CSRF) does
        return 403
    ct = (content_type or "").split(";")[0].strip().lower()
    if ct != "application/json":
        return 415
    if token and not hmac.compare_digest(token_header or "", token):
        return 403
    return None


def _calibration(ref):
    if ref not in _CALIB:
        _CALIB[ref] = vlm_core.load_calibration(safe_calib_path(STATE["calib_dir"], ref))
    return _CALIB[ref]


class VLM:
    def __init__(self, model_id, text_tmpl, point_tmpl, revision=None):
        import torch
        from transformers import AutoProcessor, AutoModelForImageTextToText
        from qwen_vl_utils import process_vision_info

        self.torch = torch
        self.pvi = process_vision_info
        self.text_tmpl = text_tmpl
        self.point_tmpl = point_tmpl
        # trust_remote_code is required to load Qwen3-VL (its processor/model classes live in the
        # model repo). Pin --revision to a commit hash to freeze the executed code for supply-chain
        # safety; the default tracks the published revision.
        self.proc = AutoProcessor.from_pretrained(
            model_id, revision=revision, trust_remote_code=True
        )
        self.model = AutoModelForImageTextToText.from_pretrained(
            model_id, revision=revision, torch_dtype="auto", device_map="cuda", trust_remote_code=True
        )
        self.model.eval()

    def _gen(self, path, prompt):
        msgs = [{"role": "user", "content": [
            {"type": "image", "image": path}, {"type": "text", "text": prompt}]}]
        text = self.proc.apply_chat_template(msgs, tokenize=False, add_generation_prompt=True)
        ii, vi = self.pvi(msgs)
        inp = self.proc(text=[text], images=ii, videos=vi,
                        padding=True, return_tensors="pt").to("cuda")
        with self.torch.no_grad():
            g = self.model.generate(**inp, max_new_tokens=96, do_sample=False)
        return self.proc.batch_decode(
            g[:, inp.input_ids.shape[1]:], skip_special_tokens=True
        )[0].strip()

    def ask(self, path, q):
        return self._gen(path, self.text_tmpl.format(q=q))

    def point(self, path, q):
        from PIL import Image

        w, h = Image.open(path).size
        raw = self._gen(path, self.point_tmpl.format(w=w, h=h, q=q))
        # vlm_core owns the 0-1000 -> pixel conversion (single source of truth; the Rust client never
        # rescales), with range-validation + bounds-clamp so a stray reply can't misclick.
        return vlm_core.rescale_point(vlm_core.parse_point(raw), w, h)


class Handler(BaseHTTPRequestHandler):
    def _send(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def _body(self):
        ln = int(self.headers.get("Content-Length", 0) or 0)
        return json.loads(self.rfile.read(ln).decode()) if ln else {}

    def _host_ok(self):
        if host_allowed(self.headers.get("Host")):
            return True
        self._send(403, {"error": "forbidden"})
        return False

    def do_GET(self):
        if not self._host_ok():
            return
        if self.path.startswith("/health"):
            self._send(200, {"ready": STATE["ready"], "model": STATE["model"],
                             "revision": STATE["revision"]})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self):
        code = post_gate(self.headers.get("Host"), self.headers.get("Origin"),
                         self.headers.get("Content-Type"), self.headers.get("X-VLM-Token"),
                         STATE["token"])
        if code:
            self._send(code, {"error": "forbidden" if code == 403 else "unsupported media type"})
            return
        if not STATE["ready"]:
            self._send(503, {"error": "model loading"})
            return
        try:
            req = self._body()
            frame = req.get("frame")
            if not isinstance(frame, str) or not os.path.isfile(frame):
                self._send(400, {"error": "bad frame"})
                return
            if self.path.startswith("/read"):
                calib = _calibration(req.get("calibration", "catlin6max"))
                doc = vlm_core.read(frame, calib, STATE["vlm"].ask)
                self._send(200, {"doc": doc})
            elif self.path.startswith("/ground"):
                pt = vlm_core.ground(frame, req["target"], STATE["vlm"].point)
                self._send(200, {"point": pt})
            else:
                self._send(404, {"error": "not found"})
        except ValueError as e:  # bad calibration ref etc. -> generic 400, detail to the server log
            self._send(400, {"error": "bad request"})
            sys.stderr.write(f"[vlm-sidecar] 400: {e!r}\n")
        except Exception as e:  # noqa: BLE001 - any failure is an abstain signal to the connector
            self._send(500, {"error": "internal error"})
            sys.stderr.write(f"[vlm-sidecar] 500: {e!r}\n")

    def log_message(self, *a):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8807)
    ap.add_argument("--model", default="Qwen/Qwen3-VL-8B-Instruct")
    ap.add_argument("--revision", default=None, help="pin the model repo to a commit hash")
    ap.add_argument("--calib-dir", default=os.path.join(HERE, "calibration"))
    args = ap.parse_args()
    STATE["calib_dir"] = args.calib_dir
    STATE["model"] = args.model
    STATE["revision"] = args.revision

    read_prompts = vlm_core.load_prompts(os.path.join(HERE, "prompts", "read.md"))
    ground_prompts = vlm_core.load_prompts(os.path.join(HERE, "prompts", "ground.md"))

    srv = HTTPServer((args.host, args.port), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    print(f"sidecar listening on {args.host}:{args.port}; loading {args.model} ...", flush=True)
    STATE["vlm"] = VLM(args.model, read_prompts["text_template"], ground_prompts["point_template"],
                       revision=args.revision)
    STATE["ready"] = True
    print("model ready", flush=True)
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        srv.shutdown()


if __name__ == "__main__":
    main()
