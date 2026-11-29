"""Station-scoped spoken audio. The bookmark tracks delivered, paced audio, including on disconnect."""
import asyncio
import errno
import hashlib
import io
import json
import math
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
import threading
import time

import httpx
from fastapi import HTTPException
from library import text
from podcast_feed import MAX_AUDIO, episodes, fetch, public_url

FORMATS = "mov,mp3,ogg,flac,wav,matroska"
INPUT = ["-protocol_whitelist", "file,pipe", "-format_whitelist", FORMATS]
RATE = 16000  # MP3, 128 kbit/s
FUNCTIONS = {
    "spoken_library": ("List this station's imported books and podcast episodes, bookmarks and chapters.", {}),
    "resume_spoken_audio": ("Continue a book or podcast on this speaker at its saved bookmark. Omit item for the last book/episode. Use kind book or podcast if specified. Never cache.", {"item": {"type": "string", "description": "Exact title or ID"}, "kind": {"type": "string", "enum": ["book", "podcast"]}}),
    "pause_spoken_audio": ("Pause the active book or podcast and save its bookmark. Do not cache.", {}),
    "seek_spoken_audio": ("Jump within the active book or podcast by a signed number of seconds or go to a chapter, numbered starting at 1. Do not cache.", {"seconds": {"type": "integer"}, "chapter": {"type": "integer"}}),
    "sleep_after_chapter": ("Turn on/off automatic stop at the end of the current audiobook chapter or podcast episode, preserving the bookmark. Never cache.", {"enabled": {"type": "boolean"}}),
}


def probe(path, fallback):
    try:
        result = subprocess.run(["ffprobe", "-v", "error", *INPUT, "-show_entries",
                                 "format=duration:format_tags=title:chapter=start_time:chapter_tags=title:stream=codec_type",
                                 "-of", "json", "-i", str(path)], timeout=35, capture_output=True, check=True)
        info = json.loads(result.stdout)
        duration = float(info["format"]["duration"])
        if not math.isfinite(duration) or duration <= 0 or not any(
                stream["codec_type"] == "audio" for stream in info["streams"]):
            raise ValueError()
        marks = {}
        for mark in info.get("chapters", []):
            start = float(mark["start_time"])
            if 0 <= start < duration:
                marks[start] = (mark.get("tags", {}).get("title") or f"Глава {len(marks) + 1}")[:200]
        if 0 not in marks:
            marks[0] = "Начало"
        title = (info["format"].get("tags", {}).get("title") or fallback).strip()[:240]
        return title or "Аудиозапись", duration, json.dumps([{"start": k, "title": marks[k]} for k in sorted(marks)])
    except (subprocess.SubprocessError, OSError, KeyError, ValueError, TypeError) as error:
        raise HTTPException(422, "Не удалось прочитать аудиофайл и определить его длительность") from error


class Spoken:
    def __init__(self, directory):
        self.directory = directory / "spoken"
        self.directory.mkdir(exist_ok=True)
        self.db = sqlite3.connect(self.directory / "catalog.sqlite3")
        self.db.row_factory = sqlite3.Row
        self.db.execute("""CREATE TABLE IF NOT EXISTS items (
            id TEXT PRIMARY KEY, duid TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
            series TEXT NOT NULL DEFAULT '', enclosure TEXT, duration REAL NOT NULL DEFAULT 0,
            chapters TEXT NOT NULL DEFAULT '[]', position REAL NOT NULL DEFAULT 0, touched REAL NOT NULL DEFAULT 0
        )""")
        for old in self.directory.glob("*.part"):
            old.unlink(missing_ok=True)
        self.closing = threading.Event()
        self.downloads = {}
        self.errors = {}
        self.transfers = asyncio.Semaphore(2)

    def temporary(self):
        return tempfile.NamedTemporaryFile(dir=self.directory, suffix=".part", delete=False)

    def item(self, duid, key, kind=None):
        if kind not in (None, "book", "podcast"):
            raise HTTPException(422, "Неизвестный тип аудиозаписи")
        if key is not None:
            key = text(key, "Запись", 240)
            rows = self.db.execute("""SELECT * FROM items WHERE duid=? AND (id=? OR title=?)
                    AND (? IS NULL OR kind=?) LIMIT 2""", (duid, key, key, kind, kind)).fetchall()
            if len(rows) > 1:
                raise HTTPException(409, "Есть несколько записей с таким названием. Уточните выпуск")
            row = rows[0] if rows else None
        else:
            row = self.db.execute("""SELECT * FROM items WHERE duid=? AND duration>0 AND (? IS NULL OR kind=?)
                                      ORDER BY touched DESC,rowid DESC LIMIT 1""", (duid, kind, kind)).fetchone()
        if not row:
            raise HTTPException(404, "Аудиозапись не найдена в библиотеке этой колонки")
        return row

    def snapshot(self, bridge, duid):
        result = []
        for row in self.db.execute("""SELECT id,kind,title,series,duration,chapters,position,touched FROM items
                                      WHERE duid=? ORDER BY touched DESC,rowid DESC""", (duid,)):
            item = dict(row)
            item["chapters"] = json.loads(item["chapters"])
            item["downloading"] = item["id"] in self.downloads
            item["error"] = self.errors.get(item["id"])
            result.append(item)
        session = bridge.sessions.get(duid)
        active = None
        if session and session.spoken_id:
            active = {"id": session.spoken_id, "state": session.state, "position": session.offset / RATE,
                      "sleep_at": session.chapter_end, "error": session.error}
        return {"duid": duid, "items": result, "active": active}

    async def upload(self, duid, title, request):
        async with self.transfers:
            with self.temporary() as file:
                path = Path(file.name)
                try:
                    size = 0
                    async for chunk in request.stream():
                        size += len(chunk)
                        if size > MAX_AUDIO:
                            raise HTTPException(413, "Аудиофайл больше 512 МиБ")
                        file.write(chunk)
                    file.flush()
                    label, duration, chapters = await asyncio.to_thread(probe, path, title)
                    key = secrets.token_hex(16)
                    with self.db:
                        self.db.execute("""INSERT INTO items(id,duid,kind,title,duration,chapters)
                                           VALUES(?,?,'book',?,?,?)""", (key, duid, label, duration, chapters))
                        os.replace(path, self.directory / key)
                except OSError as error:
                    if error.errno == errno.ENOSPC:
                        raise HTTPException(507, "На сервере недостаточно места для аудиофайла") from error
                    raise
                finally:
                    path.unlink(missing_ok=True)

    async def feed(self, duid, url):
        public_url(url)
        buf = io.BytesIO()
        async with self.transfers:
            source = await asyncio.to_thread(fetch, url, buf, 5 * 1024 * 1024, time.monotonic() + 25, self.closing)
        found = episodes(buf.getvalue(), source)
        with self.db:
            for guid, title, series, enclosure in reversed(found):
                key = hashlib.sha256(f"{duid}\0{url}\0{guid}".encode()).hexdigest()[:32]
                self.db.execute("""INSERT INTO items(id,duid,kind,title,series,enclosure) VALUES(?,?,'podcast',?,?,?)
                                   ON CONFLICT(id) DO UPDATE SET title=excluded.title,series=excluded.series,
                                   enclosure=excluded.enclosure""", (key, duid, title, series, enclosure))

    def download(self, row):
        key = row["id"]
        if row["duration"] or key in self.downloads:
            return
        if not row["enclosure"]:
            raise HTTPException(422, "У выпуска нет аудиовложения")
        self.errors.pop(key, None)
        self.downloads[key] = asyncio.create_task(self._download(row))

    async def _download(self, row):
        key = row["id"]
        try:
            async with self.transfers:
                with self.temporary() as file:
                    path = Path(file.name)
                    try:
                        # Keep the temporary file alive until the blocking reader has finished.
                        await asyncio.to_thread(fetch, row["enclosure"], file, MAX_AUDIO, time.monotonic() + 600, self.closing)
                        file.flush()
                        _, duration, chapters = await asyncio.to_thread(probe, path, row["title"])
                        with self.db:
                            self.db.execute("UPDATE items SET duration=?,chapters=? WHERE id=?", (duration, chapters, key))
                            os.replace(path, self.directory / key)
                    finally:
                        path.unlink(missing_ok=True)
        except Exception as error:
            self.errors[key] = error.detail if isinstance(error, HTTPException) else "Не удалось скачать выпуск"
        finally:
            self.downloads.pop(key, None)

    def bookmark(self, session):
        if session.spoken_id:
            with self.db:
                self.db.execute("UPDATE items SET position=?,touched=? WHERE id=? AND duid=?",
                                (session.offset / RATE, time.time(), session.spoken_id, session.duid))

    async def command(self, bridge, duid, action, args):
        session = bridge.sessions.get(duid)
        active = session and session.spoken_id
        if action == "spoken_library":
            pass
        elif action == "import_feed":
            await self.feed(duid, text(args.get("url"), "RSS", 4096))
        elif action == "download_episode":
            self.download(self.item(duid, text(args.get("item"), "Выпуск", 240)))
        elif action == "remove_item":
            row = self.item(duid, text(args.get("item"), "Запись", 240))
            if row["id"] in self.downloads:
                raise HTTPException(409, "Выпуск ещё загружается")
            if active == row["id"]:
                await bridge.stop(session)
                bridge.sessions.pop(duid, None)
            with self.db:
                self.db.execute("DELETE FROM items WHERE id=? AND duid=?", (row["id"], duid))
            (self.directory / row["id"]).unlink(missing_ok=True)
            self.errors.pop(row["id"], None)
        elif action == "resume_spoken_audio":
            row = self.item(duid, args.get("item"), args.get("kind"))
            if not row["duration"]:
                self.download(row)
                raise HTTPException(409, "Выпуск загружается. Включите его, когда загрузка завершится")
            if active != row["id"] or session.state in ("stopped", "finished", "error"):
                session = await bridge.new_session(duid, row["title"], row["duration"], False)
                session.spoken_id = row["id"]
                session.offset = int(row["position"] * RATE) if row["position"] < row["duration"] else 0
            if session.state not in ("playing", "buffering"):
                if session.offset / RATE >= row["duration"]:
                    session.offset = 0
                await bridge.play(session)
                self.bookmark(session)
        elif not active:
            raise HTTPException(409, "На колонке сейчас нет открытой книги или подкаста")
        elif args.get("item", active) != active:
            raise HTTPException(409, "На колонке уже открыта другая запись")
        elif action == "pause_spoken_audio":
            if session.state in ("playing", "buffering"):
                async with session.commands:
                    session.state = "paused"
                    session.revision += 1
                    self.bookmark(session)
                    try:
                        await bridge.push(session, "audio_stop", {})
                    except (httpx.HTTPError, RuntimeError) as error:
                        session.error = "Колонка не подтвердила паузу"
                        raise HTTPException(502, session.error) from error
        else:
            row = self.item(duid, active)
            chapters = json.loads(row["chapters"])
            if action == "sleep_after_chapter":
                enabled = args.get("enabled", True)
                if type(enabled) is not bool:
                    raise HTTPException(422, "Укажите, нужен ли сон в конце главы")
                session.chapter_end = next((c["start"] for c in chapters if c["start"] > session.offset / RATE),
                                           row["duration"]) if enabled else None
            elif action == "seek_spoken_audio":
                if "chapter" in args and "seconds" not in args and type(args["chapter"]) is int and 1 <= args["chapter"] <= len(chapters):
                    position = chapters[args["chapter"] - 1]["start"]
                elif "chapter" not in args and type(args.get("seconds")) is int:
                    position = min(max(0, session.offset / RATE + args["seconds"]), max(0, row["duration"] - 0.1))
                else:
                    raise HTTPException(422, "Укажите сдвиг в секундах или номер главы")
                playing = session.state in ("playing", "buffering")
                session.revision += 1
                session.offset = int(position * RATE)
                if session.chapter_end is not None:
                    session.chapter_end = next((c["start"] for c in chapters if c["start"] > position), row["duration"])
                self.bookmark(session)
                if playing:
                    await bridge.play(session)
                else:
                    session.state = "paused"
            else:
                raise HTTPException(422, "Неизвестная команда аудиокниги")
        return self.snapshot(bridge, duid)

    async def stream(self, session, revision):
        key = session.spoken_id
        listener = session.listener = secrets.token_hex(8)
        session.state = "playing"
        proc = None
        started = checkpoint = time.monotonic()
        offset = session.offset
        current = lambda: session.revision == revision and session.listener == listener and session.state == "playing"
        try:
            proc = await asyncio.create_subprocess_exec("ffmpeg", "-nostdin", "-loglevel", "error", *INPUT,
                "-ss", str(offset / RATE), "-i", str(self.directory / key), "-map", "0:a:0", "-vn", "-sn", "-dn",
                "-threads", "1", "-ar", "44100", "-ac", "2", "-codec:a", "libmp3lame", "-b:a", "128k",
                "-write_xing", "0", "-id3v2_version", "0", "-f", "mp3", "pipe:1",
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
            while current():
                remaining = int(session.chapter_end * RATE) - session.offset if session.chapter_end is not None else 4096
                if remaining <= 0:
                    session.state = "paused"
                    session.chapter_end = None
                    break
                chunk = await proc.stdout.read(min(4096, remaining))
                if not current():
                    break
                if not chunk:
                    if await proc.wait():
                        raise RuntimeError("decoder failed")
                    session.offset = int(session.duration * RATE)
                    session.state = "finished"
                    session.chapter_end = None
                    break
                session.offset += len(chunk)
                yield chunk
                if time.monotonic() - checkpoint >= 3:
                    self.bookmark(session)
                    checkpoint = time.monotonic()
                await asyncio.sleep(max(0, (session.offset - offset) / RATE - (time.monotonic() - started) - .25))
        except Exception:
            if current():
                session.error = "Не удалось воспроизвести аудиофайл"
                session.state = "error"
        finally:
            if current():
                session.state = "paused"
            if session.revision == revision and session.listener == listener:
                self.bookmark(session)
                session.listener = None
            if proc and proc.returncode is None:
                try:
                    proc.kill()
                except ProcessLookupError:
                    pass
                await proc.communicate()
