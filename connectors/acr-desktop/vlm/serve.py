#!/usr/bin/env python3
"""Resident VLM sidecar: holds Qwen3-VL-8B in memory and serves loopback /read, /ground, /health.

The Kestrel desktop connector (reader.source: vlm / control.source: vlm) is the only client.
Binds 127.0.0.1 by default. Start it with scripts/vlm-setup.sh. Prompts come from prompts/*.md,
per-table calibrations from calibration/*.json. /health reports ready:false while the model loads
so the connector fails closed instead of reading through an unready model.
"""
import os
import sys
import json
import argparse
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import vlm_core  # noqa: E402

STATE = {"vlm": None, "ready": False, "calib_dir": os.path.join(HERE, "calibration")}
_CALIB = {}


def _calibration(ref):
    if ref not in _CALIB:
        _CALIB[ref] = vlm_core.load_calibration(os.path.join(STATE["calib_dir"], f"{ref}.json"))
    return _CALIB[ref]


class VLM:
    def __init__(self, model_id, text_tmpl, point_tmpl):
        import torch
        from transformers import AutoProcessor, AutoModelForImageTextToText
        from qwen_vl_utils import process_vision_info

        self.torch = torch
        self.pvi = process_vision_info
        self.text_tmpl = text_tmpl
        self.point_tmpl = point_tmpl
        self.proc = AutoProcessor.from_pretrained(model_id, trust_remote_code=True)
        self.model = AutoModelForImageTextToText.from_pretrained(
            model_id, torch_dtype="auto", device_map="cuda", trust_remote_code=True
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
        p = vlm_core.parse_point(raw)
        if p is not None:
            p = [p[0] / 1000.0 * w, p[1] / 1000.0 * h]  # Qwen3-VL emits 0-1000 normalized -> pixels
        return p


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

    def do_GET(self):
        if self.path.startswith("/health"):
            self._send(200, {"ready": STATE["ready"]})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self):
        if not STATE["ready"]:
            self._send(503, {"error": "model loading"})
            return
        try:
            req = self._body()
            if self.path.startswith("/read"):
                calib = _calibration(req.get("calibration", "catlin6max"))
                doc = vlm_core.read(req["frame"], calib, STATE["vlm"].ask)
                self._send(200, {"doc": doc})
            elif self.path.startswith("/ground"):
                pt = vlm_core.ground(req["frame"], req["target"], STATE["vlm"].point)
                self._send(200, {"point": pt})
            else:
                self._send(404, {"error": "not found"})
        except Exception as e:  # noqa: BLE001 - any failure is an abstain signal to the connector
            self._send(500, {"error": repr(e)})

    def log_message(self, *a):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8807)
    ap.add_argument("--model", default="Qwen/Qwen3-VL-8B-Instruct")
    ap.add_argument("--calib-dir", default=os.path.join(HERE, "calibration"))
    args = ap.parse_args()
    STATE["calib_dir"] = args.calib_dir

    read_prompts = vlm_core.load_prompts(os.path.join(HERE, "prompts", "read.md"))
    ground_prompts = vlm_core.load_prompts(os.path.join(HERE, "prompts", "ground.md"))

    srv = HTTPServer((args.host, args.port), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    print(f"sidecar listening on {args.host}:{args.port}; loading {args.model} ...", flush=True)
    STATE["vlm"] = VLM(args.model, read_prompts["text_template"], ground_prompts["point_template"])
    STATE["ready"] = True
    print("model ready", flush=True)
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        srv.shutdown()


if __name__ == "__main__":
    main()
