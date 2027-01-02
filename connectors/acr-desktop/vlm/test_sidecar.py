"""Task 1 contract tests for the VLM sidecar.

- test_read_doc_shape_from_injected_answers: COMMITTABLE, no model, no real frame.
  Proves vlm_core.read assembles a well-formed FrameState doc from injected answers.
- test_health_ready / test_read_matches_ground_truth / test_ground_on_target: LAB ONLY
  (needs the resident Qwen3-VL-8B + the .secrets frames). Exercise the real HTTP service.
  They skip automatically off-lab, the same way the OCR numeric tests skip without tesseract.
"""
import os
import sys
import json
import time
import socket
import tempfile
import subprocess
import urllib.request

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import vlm_core  # noqa: E402
import serve  # noqa: E402  (light import: torch loads only inside VLM.__init__)

CATLIN6MAX = vlm_core.load_calibration(os.path.join(HERE, "calibration", "catlin6max.json"))

TABLECROP = os.path.expanduser("~/kestrel-vlm-loop/.secrets/caps/tablecrop.png")
HEROTURN = "/home/steven-reid/nn-reading-spike/frames/heroturn_3c9c_headsup.png"
VENV_PY = os.path.expanduser("~/vlm-bakeoff/venv/bin/python")

LAB = os.path.exists(VENV_PY) and os.path.exists(TABLECROP) and os.path.exists(HEROTURN)
lab_only = pytest.mark.skipif(
    not LAB, reason="needs resident Qwen3-VL-8B + .secrets frames (lab only)"
)


def approx(a, b, t=0.02):
    return a is not None and abs(a - b) <= t


def canned_ask(path, prompt):
    # Benign answer: money()->None, cards()->[], yes()->False. Exercises doc assembly, not values.
    return "none"


def _synth_frame():
    from PIL import Image

    p = os.path.join(tempfile.mkdtemp(prefix="vlmtest_"), "synth.png")
    Image.new("RGB", (1280, 800), (10, 60, 20)).save(p)
    return p


def test_read_doc_shape_from_injected_answers():
    doc = vlm_core.read(_synth_frame(), CATLIN6MAX, ask=canned_ask)
    assert set(doc) >= {"players", "board", "hole", "numbers", "button"}
    assert {"pot", "sb", "bb", "ante"} <= set(doc["numbers"])
    assert all({"id", "stack", "bet", "in_hand"} <= set(p) for p in doc["players"])


def test_rescale_point_grid_to_pixels():
    # the 0-1000 grid maps linearly to frame pixels, clamped to bounds.
    assert vlm_core.rescale_point(None, 1280, 800) is None
    assert vlm_core.rescale_point([500, 500], 1280, 800) == [640, 400]
    assert vlm_core.rescale_point([0, 0], 1280, 800) == [0, 0]
    assert vlm_core.rescale_point([1000, 1000], 1280, 800) == [1279, 799]  # clamped into frame
    # a reply clearly OUTSIDE the 0-1000 grid (e.g. pixel coords after a model/prompt swap) is a
    # protocol mismatch -> rejected, so the connector abstains/falls back instead of misclicking.
    assert vlm_core.rescale_point([1280, 800], 1280, 800) is None


# ------------------------------------------------- committable security-hardening unit tests

def test_safe_calib_path_accepts_valid():
    p = serve.safe_calib_path(os.path.join(HERE, "calibration"), "catlin6max")
    assert os.path.basename(p) == "catlin6max.json"
    assert os.path.dirname(p).endswith("calibration")


@pytest.mark.parametrize("bad", ["../secrets", "a/b", "", "..", "foo.bar", "x/../y", "/etc/passwd"])
def test_safe_calib_path_rejects_traversal(bad):
    with pytest.raises(ValueError):
        serve.safe_calib_path(os.path.join(HERE, "calibration"), bad)


@pytest.mark.parametrize(
    "host", ["127.0.0.1", "127.0.0.1:8807", "localhost", "localhost:8807", "[::1]:8807", "::1"]
)
def test_host_allowed_loopback(host):
    assert serve.host_allowed(host) is True


@pytest.mark.parametrize(
    "host", ["evil.com", "evil.com:8807", "10.0.0.5:8807", "", None, "attacker.127.0.0.1.nip.io"]
)
def test_host_allowed_rejects_nonloopback(host):
    assert serve.host_allowed(host) is False


@pytest.mark.parametrize(
    "host,origin,ct,token_hdr,token,expect",
    [
        ("127.0.0.1:8807", None, "application/json", None, None, None),            # allowed
        ("127.0.0.1", None, "application/json; charset=utf-8", None, None, None),  # CT params ok
        ("evil.com", None, "application/json", None, None, 403),                   # bad host
        ("127.0.0.1", "http://evil.com", "application/json", None, None, 403),     # cross-origin
        ("127.0.0.1", None, "text/plain", None, None, 415),                        # non-JSON body
        ("127.0.0.1", None, None, None, None, 415),                                # missing CT
        ("127.0.0.1", None, "application/json", "bad", "good", 403),               # token mismatch
        ("127.0.0.1", None, "application/json", "good", "good", None),             # token match
        ("127.0.0.1", None, "application/json", None, "good", 403),                # token required
    ],
)
def test_post_gate(host, origin, ct, token_hdr, token, expect):
    assert serve.post_gate(host, origin, ct, token_hdr, token) == expect


# --------------------------------------------------------------------------- lab-only service

def _free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


@pytest.fixture(scope="module")
def service():
    port = _free_port()
    env = dict(os.environ, CUDA_DEVICE_ORDER="PCI_BUS_ID", CUDA_VISIBLE_DEVICES="2")
    proc = subprocess.Popen(
        [VENV_PY, os.path.join(HERE, "serve.py"), "--port", str(port), "--host", "127.0.0.1"],
        env=env,
        cwd=HERE,
    )
    base = f"http://127.0.0.1:{port}"
    try:
        for _ in range(240):
            if proc.poll() is not None:
                raise RuntimeError("serve.py exited during startup")
            try:
                r = json.load(urllib.request.urlopen(base + "/health", timeout=2))
                if r.get("ready"):
                    break
            except Exception:
                pass
            time.sleep(1)
        else:
            raise RuntimeError("serve.py /health not ready in time")
        yield base
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except Exception:
            proc.kill()


def _post(base, path, payload):
    data = json.dumps(payload).encode()
    req = urllib.request.Request(
        base + path, data=data, headers={"Content-Type": "application/json"}
    )
    return json.load(urllib.request.urlopen(req, timeout=180))


@lab_only
def test_health_ready(service):
    r = json.load(urllib.request.urlopen(service + "/health", timeout=5))
    assert r.get("ready") is True


@lab_only
def test_read_matches_ground_truth(service):
    doc = _post(service, "/read", {"frame": TABLECROP, "calibration": "catlin6max"})["doc"]
    byid = {p["id"]: p for p in doc["players"]}
    assert approx(doc["numbers"]["pot"]["value"], 0.05) and doc["board"] == []
    assert approx(byid["seat_bl"]["stack"], 1.98) and byid["seat_bl"]["in_hand"]
    assert approx(byid["seat_tc"]["stack"], 3.12) and byid["seat_tc"]["in_hand"]
    assert approx(byid["seat_tr"]["stack"], 2.0) and byid["seat_tr"]["in_hand"]
    assert approx(byid["seat_bc"]["stack"], 2.69) and not byid["seat_bc"]["in_hand"]
    assert approx(byid["seat_cr"]["stack"], 2.40) and not byid["seat_cr"]["in_hand"]
    assert doc["button"] is not None


@lab_only
def test_ground_on_target(service):
    pr = _post(service, "/ground", {"frame": HEROTURN, "target": "the Raise or Bet button"})["point"]
    pf = _post(service, "/ground", {"frame": HEROTURN, "target": "the Fold button"})["point"]
    assert pr and 1050 < pr[0] < 1270 and 690 < pr[1] < 745
    assert pf and 700 < pf[0] < 950 and 690 < pf[1] < 745
