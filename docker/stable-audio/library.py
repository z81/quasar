"""Station-scoped collection. Audio and its catalog entry are committed together."""

import secrets
import sqlite3
from dataclasses import dataclass
from pathlib import Path

from fastapi import HTTPException


def text(value, label, limit=100):
    if not isinstance(value, str) or not 1 <= len(value.strip()) <= limit:
        raise HTTPException(422, f"{label}: от 1 до {limit} символов")
    return value.strip()


@dataclass(frozen=True)
class Clip:
    path: Path
    prompt: str
    duration: int
    id: str
    title: str | None = None


class Library:
    def __init__(self, directory):
        self.directory = directory
        self.db = sqlite3.connect(directory / "music.sqlite3")
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
            PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS tracks(
                id TEXT PRIMARY KEY, station TEXT NOT NULL, title TEXT NOT NULL,
                prompt TEXT NOT NULL, duration INTEGER NOT NULL, audio BLOB NOT NULL,
                UNIQUE(station,title)
            );
            CREATE TABLE IF NOT EXISTS recent_radio(
                station TEXT NOT NULL, id TEXT NOT NULL, prompt TEXT NOT NULL,
                duration INTEGER NOT NULL, audio BLOB NOT NULL,
                aired_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                PRIMARY KEY(station,id)
            );
            CREATE TABLE IF NOT EXISTS generated_previews(
                station TEXT NOT NULL, id TEXT NOT NULL, prompt TEXT NOT NULL,
                duration INTEGER NOT NULL, audio BLOB NOT NULL,
                ready_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                PRIMARY KEY(station,id)
            );
            CREATE TABLE IF NOT EXISTS membership(
                station TEXT NOT NULL, playlist TEXT NOT NULL,
                track TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
                UNIQUE(station,playlist,track)
            );
            CREATE TABLE IF NOT EXISTS styles(
                station TEXT NOT NULL, name TEXT NOT NULL, prompt TEXT NOT NULL,
                PRIMARY KEY(station,name)
            );
        """)

    def snapshot(self, station):
        tracks = [dict(r, playlists=[]) for r in self.db.execute(
            "SELECT id,title,prompt,duration FROM tracks WHERE station=? ORDER BY rowid DESC", (station,))]
        by_id = {track["id"]: track for track in tracks}
        for row in self.db.execute("SELECT track,playlist FROM membership WHERE station=? ORDER BY rowid", (station,)):
            by_id[row["track"]]["playlists"].append(row["playlist"])
        styles = [dict(row) for row in self.db.execute(
            "SELECT name,prompt FROM styles WHERE station=? ORDER BY name", (station,))]
        recent = [dict(row) for row in self.db.execute(
            """SELECT r.id,r.prompt,r.duration,r.aired_at,
                      EXISTS(SELECT 1 FROM tracks t WHERE t.id=r.id AND t.station=r.station) AS saved
               FROM recent_radio r WHERE r.station=? ORDER BY r.rowid DESC""", (station,))]
        return {"duid": station, "tracks": tracks, "styles": styles,
                "recent": [dict(row, saved=bool(row["saved"])) for row in recent]}

    def remember_radio(self, station, clip):
        with self.db:
            self.db.execute("INSERT OR IGNORE INTO recent_radio(station,id,prompt,duration,audio) VALUES(?,?,?,?,?)",
                            (station, clip.id, clip.prompt, clip.duration, clip.path.read_bytes()))
            self.db.execute("""DELETE FROM recent_radio WHERE station=? AND rowid NOT IN (
                SELECT rowid FROM recent_radio WHERE station=? ORDER BY rowid DESC LIMIT 5)""", (station, station))

    def remember_generation(self, station, clip):
        with self.db:
            self.db.execute("INSERT INTO generated_previews(station,id,prompt,duration,audio) VALUES(?,?,?,?,?)",
                            (station, clip.id, clip.prompt, clip.duration, clip.path.read_bytes()))
            self.db.execute("""DELETE FROM generated_previews WHERE station=? AND rowid NOT IN (
                SELECT rowid FROM generated_previews WHERE station=? ORDER BY rowid DESC LIMIT 5)""", (station, station))

    def recent_generations(self, station):
        return [dict(row) for row in self.db.execute(
            "SELECT id,prompt,duration,ready_at FROM generated_previews WHERE station=? ORDER BY rowid",
            (station,))]

    def collect_generation(self, station, track_id):
        if self.db.execute("SELECT 1 FROM tracks WHERE station=? AND id=?", (station, track_id)).fetchone():
            return
        row = self.db.execute("SELECT * FROM generated_previews WHERE station=? AND id=?", (station, track_id)).fetchone()
        if row is None:
            raise HTTPException(404, "Этот трек больше не доступен в последних генерациях")
        self._save_row(station, row, f"{row['prompt'][:72]} · {row['id'][:8]}")

    def keep_recent(self, station, track_id, current, title):
        if track_id is not None:
            row = self.db.execute("SELECT * FROM recent_radio WHERE station=? AND id=?", (station, track_id)).fetchone()
        else:
            row = self.db.execute("SELECT * FROM recent_radio WHERE station=? AND id IS NOT ? ORDER BY rowid DESC LIMIT 1",
                                  (station, current)).fetchone()
        if row is None:
            raise HTTPException(404, "Предыдущего фрагмента радио пока нет")
        title = text(title, "Название трека") if title is not None else f"Радио · {row['aired_at'][:19].replace('T', ' ')} UTC"
        self._save_row(station, row, title)

    def _save_row(self, station, row, title):
        try:
            with self.db:
                self.db.execute("""INSERT INTO tracks(id,station,title,prompt,duration,audio)
                    VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING""",
                    (row["id"], station, title, row["prompt"], row["duration"], row["audio"]))
        except sqlite3.IntegrityError as err:
            raise HTTPException(409, "Трек с таким названием уже есть") from err

    def save(self, station, clip, title):
        title = text(title, "Название трека")
        try:
            with self.db:
                self.db.execute("""INSERT INTO tracks(id,station,title,prompt,duration,audio)
                    VALUES (?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING""",
                    (clip.id, station, title, clip.prompt, clip.duration, clip.path.read_bytes()))
        except sqlite3.IntegrityError as err:
            raise HTTPException(409, "Трек с таким названием уже есть") from err

    def track(self, station, key):
        row = self.db.execute("SELECT id,title,prompt,duration FROM tracks WHERE station=? AND (id=? OR title=?) ORDER BY id=? DESC LIMIT 1",
                              (station, key, key, key)).fetchone()
        if row is None:
            raise HTTPException(404, "Трек не найден")
        return row

    def audio(self, station, track_id):
        row = self.db.execute("""SELECT audio FROM tracks WHERE station=?1 AND id=?2 UNION ALL
            SELECT audio FROM generated_previews WHERE station=?1 AND id=?2 LIMIT 1""", (station, track_id)).fetchone()
        if row is None:
            raise HTTPException(404, "Трек не найден")
        return row["audio"]

    def change_playlist(self, station, track, playlist, remove):
        playlist = text(playlist, "Название плейлиста")
        track_id = self.track(station, track)["id"]
        with self.db:
            if remove:
                self.db.execute("DELETE FROM membership WHERE station=? AND playlist=? AND track=?", (station, playlist, track_id))
            else:
                self.db.execute("INSERT OR IGNORE INTO membership VALUES(?,?,?)", (station, playlist, track_id))

    def save_style(self, station, name, prompt):
        with self.db:
            self.db.execute("INSERT INTO styles VALUES(?,?,?) ON CONFLICT(station,name) DO UPDATE SET prompt=excluded.prompt",
                            (station, text(name, "Название стиля"), text(prompt, "Описание", 1000)))

    def forget(self, station, *, track=None, style=None):
        with self.db:
            if track is not None:
                self.db.execute("DELETE FROM tracks WHERE station=? AND id=?", (station, self.track(station, track)["id"]))
            else:
                self.db.execute("DELETE FROM styles WHERE station=? AND name=?", (station, text(style, "Название стиля")))

    def playlist(self, station, name):
        ids = [r[0] for r in self.db.execute("SELECT track FROM membership WHERE station=? AND playlist=? ORDER BY rowid",
                                            (station, text(name, "Плейлист")))]
        if not ids:
            raise HTTPException(404, "Плейлист пуст или не найден")
        return ids

    def materialize(self, station, track_id):
        track = self.track(station, track_id)
        path = self.directory / f"{secrets.token_hex(16)}.mp3"
        try:
            path.write_bytes(self.audio(station, track["id"]))
        except BaseException:
            path.unlink(missing_ok=True)
            raise
        return Clip(path, track["prompt"], track["duration"], track["id"], track["title"])
