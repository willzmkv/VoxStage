"""VoxStage stdio JSON-Lines sidecar for yt-dlp and ephemeral Whisper alignment.

Protocol:
  stdin:  {"id": "<req-id>", "op": "<operation>", "args": {...}}\n
  stdout: {"id": "<req-id>", "ok": true, "data": ...}\n
          {"id": "<req-id>", "ok": false, "error": "..."}\n

All diagnostics go strictly to stderr so stdout remains clean JSON-Lines.
Exits cleanly on stdin EOF.
"""
from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from uuid import uuid4

ROOT = Path(os.environ.get("VOXSTAGE_APP_ROOT") or Path(__file__).resolve().parent).resolve()
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


def _has_module(name: str) -> bool:
    return importlib.util.find_spec(name) is not None


def _whisper_cli_main() -> int:
    """Isolated ephemeral subprocess entry point so CTranslate2 frees 100% of RAM on exit."""
    payload = json.loads(sys.stdin.read())
    audio_path = payload["audioPath"]
    plain_lyrics = payload["plainLyrics"]
    from whisper_aligner import align_song_lyrics

    result = align_song_lyrics(audio_path, plain_lyrics)
    sys.stdout.write(json.dumps({"ok": True, "data": result}, ensure_ascii=False) + "\n")
    sys.stdout.flush()
    return 0


def _handle_op(op: str, args: dict):
    if op == "ping":
        return {
            "pong": True,
            "version": "2.1.0",
            "python": f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}",
            "ytDlpAvailable": _has_module("yt_dlp"),
            "whisperAvailable": _has_module("whisper_aligner") and _has_module("faster_whisper"),
        }

    if op == "youtube_search":
        from server import youtube_search

        query = str(args.get("query") or "")
        include_youtube = bool(args.get("includeYoutube", False))
        youtube_only = bool(args.get("youtubeOnly", False))
        return {"results": youtube_search(query, include_youtube, youtube_only)}

    if op == "youtube_metadata":
        from server import youtube_video_metadata

        url = str(args.get("url") or "").strip()
        return youtube_video_metadata(url)

    if op == "whisper_align":
        audio_path = str(args.get("audioPath") or "").strip()
        plain_lyrics = str(args.get("plainLyrics") or "").strip()
        if not audio_path or not Path(audio_path).is_file():
            raise ValueError("Arquivo de áudio não encontrado para alinhamento.")
        if not plain_lyrics:
            raise ValueError("Letra vazia para alinhamento.")
        timeout_sec = max(30, min(900, int(args.get("timeoutSeconds") or 300)))
        proc = subprocess.run(
            [sys.executable, "-u", str(Path(__file__).resolve()), "--whisper-once"],
            input=json.dumps({"audioPath": audio_path, "plainLyrics": plain_lyrics}, ensure_ascii=False),
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=timeout_sec,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
        )
        if proc.returncode != 0:
            err_tail = (proc.stderr or proc.stdout or "").strip()[-400:]
            raise RuntimeError(f"Falha no alinhamento Whisper: {err_tail or 'erro desconhecido'}")
        lines = [line for line in proc.stdout.splitlines() if line.strip()]
        if not lines:
            raise RuntimeError("O subprocesso Whisper não retornou resultado.")
        parsed = json.loads(lines[-1])
        if not parsed.get("ok"):
            raise RuntimeError(parsed.get("error") or "Falha no alinhamento Whisper.")
        return parsed["data"]

    if op == "youtube_download_audio":
        url = str(args.get("url") or "").strip()
        out_dir = Path(str(args.get("outputDir") or tempfile.gettempdir())).resolve()
        out_dir.mkdir(parents=True, exist_ok=True)
        from server import valid_youtube_url, youtube_js_runtime_options
        from youtube_support import youtube_access

        if not valid_youtube_url(url):
            raise ValueError("Use um link direto de vídeo do YouTube.")

        def _download():
            import yt_dlp

            job_token = uuid4().hex
            opts = {
                "format": "bestaudio[ext=m4a]/bestaudio/best",
                "outtmpl": str(out_dir / f".sidecar-{job_token}.%(ext)s"),
                "noplaylist": True,
                "quiet": True,
                "no_warnings": True,
                "max_filesize": 512 * 1024 * 1024,
                "proxy": "",
                **youtube_js_runtime_options(),
            }
            with yt_dlp.YoutubeDL(opts) as ydl:
                info = ydl.extract_info(url, download=True)
                path = Path(ydl.prepare_filename(info))
            return {
                "path": str(path),
                "title": info.get("title") or "Música do YouTube",
                "artist": info.get("artist") or info.get("channel") or info.get("uploader") or "",
                "duration": info.get("duration"),
            }

        return youtube_access.run(None, _download)

    raise ValueError(f"Operação desconhecida no sidecar: {op}")


def main() -> int:
    if len(sys.argv) > 1 and sys.argv[1] == "--whisper-once":
        try:
            return _whisper_cli_main()
        except Exception as exc:
            sys.stdout.write(json.dumps({"ok": False, "error": str(exc)}, ensure_ascii=False) + "\n")
            sys.stdout.flush()
            return 1

    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        req_id = ""
        try:
            req = json.loads(line)
            if not isinstance(req, dict):
                raise ValueError("Pedido inválido.")
            req_id = str(req.get("id") or "")
            op = str(req.get("op") or "")
            args = req.get("args") if isinstance(req.get("args"), dict) else {}
            data = _handle_op(op, args)
            reply = {"id": req_id, "ok": True, "data": data}
        except Exception as exc:
            print(f"[sidecar] error op={req_id}: {exc}", file=sys.stderr, flush=True)
            reply = {"id": req_id, "ok": False, "error": str(exc)[:500]}
        sys.stdout.write(json.dumps(reply, ensure_ascii=False) + "\n")
        sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
