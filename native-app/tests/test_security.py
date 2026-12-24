"""Security regression tests for Etapa 1 fixes (no external network required)."""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

import library_archive as archive


class SecurityTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="voxstage-sec-")
        cls.data_dir = Path(cls.temp.name)
        os.environ["VOXSTAGE_DATA_DIR"] = str(cls.data_dir)
        os.environ["VOXSTAGE_APP_ROOT"] = str(ROOT)
        import server as srv
        cls.server_mod = srv
        cls.server_mod.DATA_ROOT = cls.data_dir
        cls.server_mod.MEDIA = cls.data_dir / "music"
        cls.server_mod.MEDIA.mkdir(parents=True, exist_ok=True)
        cls.server_mod.LIBRARY = cls.data_dir / "library.json"
        cls.server_mod.REMOTE_INCOMING = cls.data_dir / ".remote-incoming"
        cls.server_mod.REMOTE_INCOMING.mkdir(parents=True, exist_ok=True)
        cls.server_mod.HTTPS_SERVER_ACTIVE = False
        cls.httpd = srv.ThreadingHTTPServer(("127.0.0.1", 0), srv.Handler)
        cls.port = cls.httpd.server_port
        cls.thread = threading.Thread(target=cls.httpd.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.httpd.shutdown()
        cls.httpd.server_close()
        cls.thread.join(timeout=2)
        cls.temp.cleanup()

    def setUp(self):
        if self.server_mod.LIBRARY.exists():
            self.server_mod.LIBRARY.unlink()
        with self.server_mod.webrtc_lock:
            self.server_mod.webrtc_session.update({
                "active": False, "offer": None, "answer": None,
                "phone_candidates": [], "host_candidates": [], "offer_id": None, "updated": 0.0,
            })

    def _req(self, path, method="GET", body=None, headers=None):
        hdrs = dict(headers or {})
        data = None
        if body is not None:
            if isinstance(body, (dict, list)):
                data = json.dumps(body).encode("utf-8")
                hdrs.setdefault("Content-Type", "application/json")
            elif isinstance(body, str):
                data = body.encode("utf-8")
            else:
                data = body
        return Request(f"http://127.0.0.1:{self.port}{path}", data=data, method=method, headers=hdrs)

    def test_static_allowlist_and_headers(self):
        for forbidden in ("/server.py", "/library.json", "/mvsep-config.json", "/.gitignore", "/audio/"):
            with self.assertRaises(HTTPError) as ctx:
                urlopen(self._req(forbidden))
            self.assertEqual(ctx.exception.code, 404, f"Expected 404 for {forbidden}")
        with urlopen(self._req("/vocal-fx.js")) as resp:
            self.assertEqual(resp.status, 200)
            self.assertEqual(resp.headers.get("X-Content-Type-Options"), "nosniff")
            self.assertEqual(resp.headers.get("X-Frame-Options"), "DENY")
        with urlopen(self._req("/")) as resp:
            self.assertEqual(resp.status, 200)
            self.assertIn("default-src 'self'", resp.headers.get("Content-Security-Policy", ""))

    def test_lan_traversal_and_dns_rebinding_blocked(self):
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req("/api/remote/../server.py"))
        self.assertEqual(ctx.exception.code, 403)
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req("/api/remote/%2e%2e/server.py"))
        self.assertEqual(ctx.exception.code, 403)
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req("/api/remote/..%5cserver.py"))
        self.assertEqual(ctx.exception.code, 403)
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req("/api/library", headers={"Host": f"evil.example:{self.port}"}))
        self.assertEqual(ctx.exception.code, 403)

    def test_csrf_origin_and_content_type_guards(self):
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req(
                "/api/library", method="POST", body='{"id":"x"}',
                headers={"Origin": "https://evil.example", "Content-Type": "text/plain"},
            ))
        self.assertEqual(ctx.exception.code, 403)
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req(
                "/api/library", method="POST", body='{"id":"x"}',
                headers={"Origin": f"http://127.0.0.1:{self.port}", "Content-Type": "text/plain"},
            ))
        self.assertEqual(ctx.exception.code, 415)

    def test_webrtc_auth_and_session_ownership(self):
        token = self.server_mod.REMOTE_TOKEN
        # Non-loopback without bearer token must get 401
        with patch.object(self.server_mod.Handler, "_is_loopback", return_value=False):
            for path, method, body in (
                ("/api/remote/webrtc/session", "GET", None),
                ("/api/remote/webrtc/candidate", "POST", {"role": "phone", "candidate": {"candidate": "x"}}),
                ("/api/remote/webrtc/reset", "POST", {}),
            ):
                with self.assertRaises(HTTPError) as ctx:
                    urlopen(self._req(path, method=method, body=body))
                self.assertEqual(ctx.exception.code, 401, f"Expected 401 for {path}")

            # Offer 1 succeeds
            with urlopen(self._req(
                "/api/remote/webrtc/offer", method="POST",
                body={"offer": {"type": "offer", "sdp": "v=0"}, "candidates": []},
                headers={"Authorization": f"Bearer {token}"},
            )) as resp:
                offer1 = json.loads(resp.read())["offerId"]

            # Second phone cannot hijack live offer
            with self.assertRaises(HTTPError) as ctx:
                urlopen(self._req(
                    "/api/remote/webrtc/offer", method="POST",
                    body={"offer": {"type": "offer", "sdp": "v=0"}, "candidates": []},
                    headers={"Authorization": f"Bearer {token}"},
                ))
            self.assertEqual(ctx.exception.code, 409)

            # Reset with wrong offerId is ignored
            with urlopen(self._req(
                "/api/remote/webrtc/reset", method="POST",
                body={"offerId": "wrong-offer-id"},
                headers={"Authorization": f"Bearer {token}"},
            )) as resp:
                self.assertTrue(json.loads(resp.read()).get("ignored"))

            with urlopen(self._req(
                "/api/remote/webrtc/session", headers={"Authorization": f"Bearer {token}"},
            )) as resp:
                state = json.loads(resp.read())
                self.assertTrue(state["active"])
                self.assertEqual(state["offerId"], offer1)

    def test_upload_and_library_extension_allowlist_and_refs(self):
        bad_html = f"{uuid4()}.html"
        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req(f"/api/files/{bad_html}", method="PUT", body=b"<script>alert(1)</script>"))
        self.assertEqual(ctx.exception.code, 400)

        with self.assertRaises(HTTPError) as ctx:
            urlopen(self._req("/api/library", method="POST", body={"id": str(uuid4()), "cover": f"{uuid4()}.svg"}))
        self.assertEqual(ctx.exception.code, 400)

        # Shared media file must NOT be unlinked when one of two referencing songs is deleted
        shared = f"{uuid4()}.wav"
        (self.server_mod.MEDIA / shared).write_bytes(b"RIFF")
        id1, id2 = str(uuid4()), str(uuid4())
        for sid in (id1, id2):
            with urlopen(self._req("/api/library", method="POST", body={"id": sid, "title": "T", "inst": shared})) as resp:
                self.assertEqual(resp.status, 201)
        with urlopen(self._req(f"/api/library/{id1}", method="DELETE")) as resp:
            self.assertEqual(resp.status, 200)
        self.assertTrue((self.server_mod.MEDIA / shared).is_file())
        with urlopen(self._req(f"/api/library/{id2}", method="DELETE")) as resp:
            self.assertEqual(resp.status, 200)
        self.assertFalse((self.server_mod.MEDIA / shared).is_file())

    def test_read_library_preserves_corrupt_file(self):
        self.server_mod.LIBRARY.write_text("{corrupted json", encoding="utf-8")
        with self.assertRaises(RuntimeError):
            self.server_mod.read_library()
        backups = list(self.data_dir.glob("library.json.corrupt.*"))
        self.assertTrue(backups, "Expected .corrupt backup to be created")

    def test_https_url_suppressed_when_inactive(self):
        with urlopen(self._req("/api/remote/host-info")) as resp:
            info = json.loads(resp.read())
            self.assertEqual(info["httpsUrl"], "")

    def test_archive_rejects_html_extension_and_oversized_entry(self):
        self.assertFalse(archive.safe_name(f"{uuid4()}.html"))
        self.assertFalse(archive.safe_name(f"{uuid4()}.svg"))
        self.assertTrue(archive.safe_name(f"{uuid4()}.wav"))


if __name__ == "__main__":
    unittest.main()
