"""Stable Audio bridge: async generation and a bounded, continuous MP3 radio."""

import asyncio
import logging
import os
import secrets
import time
import threading
from collections import deque
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import quote

import httpx
from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import Response, StreamingResponse

from engine import Engine
from library import Clip, Library, text
from radio import render_section

log = logging.getLogger("stable-audio")
DATA = Path(os.environ.get("DATA_DIR", "/var/lib/quasar-stable-audio"))
API = os.environ.get("ALICE_API_URL", "").rstrip("/")
PUBLIC = os.environ.get("STREAM_URL", "").rstrip("/")
TOKEN = os.environ.get("ALICE_API_TOKEN", "")
BRIDGE_TOKEN = os.environ.get("BRIDGE_TOKEN", "")


def proto_struct(value):
    def wrap(item):
        if isinstance(item, bool):
            return {"boolValue": item}
        if isinstance(item, str):
            return {"stringValue": item}
        if isinstance(item, (int, float)):
            return {"numberValue": item}
        return {"structValue": proto_struct(item)}
    return {"fields": [{"key": key, "value": wrap(item)} for key, item in value.items()]}


@dataclass
class Session:
    duid: str
    prompt: str
    duration: int
    radio: bool
    id: str = field(default_factory=lambda: secrets.token_hex(24))
    stream_id: str = field(default_factory=lambda: "quasar-stable-audio-" + secrets.token_hex(16))
    state: str = "preparing"
    queue: deque = field(default_factory=deque)
    current: Clip | None = None
    section: Path | None = None
    playlist: str | None = None
    saved_queue: deque = field(default_factory=deque)
    schedule_run_id: str | None = None
    style_revision: int = 0
    offset: int = 0
    generating: bool = False
    generated: int = 0
    generation_seconds: float | None = None
    repeating: bool = False
    error: str | None = None
    revision: int = 0
    listener: str | None = None
    stopped: threading.Event = field(default_factory=threading.Event)
    changed: asyncio.Event = field(default_factory=asyncio.Event)
    commands: asyncio.Lock = field(default_factory=asyncio.Lock)
    task: asyncio.Task | None = None

    def status(self):
        return {"duid": self.duid, "id": self.id, "stream_id": self.stream_id,
                "mode": "radio" if self.radio else ("playlist" if self.playlist else "track"), "state": self.state,
                "prompt": self.prompt, "duration": self.duration, "generated": self.generated,
                "current_id": self.current.id if self.current else None,
                "current_prompt": self.current.prompt if self.current else None,
                "current_title": (self.current.title or self.current.prompt) if self.current else None,
                "queued": len(self.queue) + len(self.saved_queue), "generating": self.generating,
                "generation_seconds": self.generation_seconds, "repeating": self.repeating,
                "error": self.error}


class Bridge:
    def __init__(self):
        self.sessions = {}
        self.commands = {}
        self.library = Library(DATA)
        self.library_revisions = {}
        self.engine = Engine(DATA)
        self.ready = False
        self.error = None
        self.gpu = asyncio.Lock()
        self.client = httpx.AsyncClient(timeout=10, trust_env=False)

    async def load(self):
        try:
            await asyncio.to_thread(self.engine.load)
            self.ready = True
        except Exception as error:
            log.error("Model loading failed: %s", type(error).__name__)
            self.error = ("Hugging Face не предоставил доступ к модели Stable Audio. Примите условия модели и войдите в аккаунт на сервере."
                          if type(error).__name__ == "GatedRepoError" else
                          "Не удалось загрузить Stable Audio. Проверьте журнал сервиса.")

    def status(self, duid):
        session = self.sessions.get(duid)
        result = session.status() if session else {"duid": duid, "state": "idle"}
        model_name = {"small-music": "Small Music", "medium": "Medium"}.get(self.engine.model_name, self.engine.model_name)
        return {**result, "configured": True, "ready": self.ready, "model": f"Stable Audio 3 {model_name}",
                "library_version": self.library_revisions.get(duid, 0),
                "error": result.get("error") or self.error}

    async def push(self, session, name, payload):
        response = await self.client.post(
            f"{API}/devices/{quote(session.duid, safe='')}/push-directive",
            headers={"Authorization": f"Bearer {TOKEN}"} if TOKEN else {},
            json={"Name": name, "Type": "client_action", "Payload": proto_struct(payload), "IsLedSilent": True},
        )
        response.raise_for_status()
        if response.json().get("delivered", 0) < 1:
            raise RuntimeError("Колонка не подключена")

    async def play(self, session):
        async with session.commands:
            if session.state == "stopped":
                return
            session.revision += 1
            session.state = "buffering"
            url = f"{PUBLIC}/{session.id}.mp3?v={session.revision}"
            await self.push(session, "audio_play", {
                "background_mode": "Ducking", "callbacks": {}, "screen_type": "Music",
                "stream": {"format": "MP3", "id": session.stream_id, "type": "Track", "url": url,
                           "title": session.prompt, "subtitle": "Stable Audio"},
            })

    async def start(self, duid, arguments, radio):
        prompt = arguments.get("prompt")
        duration = arguments.get("duration", 120 if radio else 60)
        if not isinstance(prompt, str) or not 1 <= len(prompt.strip()) <= 1000:
            raise HTTPException(422, "Опишите музыку: от 1 до 1000 символов")
        if type(duration) is not int or not 10 <= duration <= 120:
            raise HTTPException(422, "Длительность должна быть целым числом от 10 до 120 секунд")
        if not self.ready:
            raise HTTPException(503, self.error or "Модель ещё загружается")
        session = await self.new_session(duid, prompt.strip(), duration, radio)
        session.task = asyncio.create_task(self.produce(session))
        return self.status(duid)

    async def new_session(self, duid, prompt, duration, radio):
        if not API or not PUBLIC:
            raise HTTPException(503, "У сервиса не настроены ALICE_API_URL и STREAM_URL")
        # Check the destination before replacing an existing job or using GPU time.
        try:
            response = await self.client.get(f"{API}/devices", headers={"Authorization": f"Bearer {TOKEN}"} if TOKEN else {})
            response.raise_for_status()
            devices = response.json()
        except (httpx.HTTPError, ValueError) as error:
            raise HTTPException(503, "Не удалось проверить подключение колонки") from error
        if not any(d.get("duid") == duid and d.get("connected") for d in devices):
            raise HTTPException(409, "Колонка не подключена")
        old = self.sessions.get(duid)
        if old:
            await self.stop(old)
        session = Session(duid, prompt, duration, radio)
        self.sessions[duid] = session
        return session

    async def play_library(self, duid, args, schedule_run_id=None):
        playlist = args.get("playlist")
        if playlist is not None:
            ids = self.library.playlist(duid, playlist)
            title = playlist
        else:
            track = self.library.track(duid, text(args.get("track"), "Трек"))
            if schedule_run_id and track["id"] != args["track"]:
                raise HTTPException(404, "Трек не найден")
            ids = [track["id"]]
            title = track["title"]
        first = self.library.materialize(duid, ids[0])
        try:
            session = await self.new_session(duid, title, first.duration, False)
        except BaseException:
            first.path.unlink(missing_ok=True)
            raise
        session.playlist = playlist
        session.schedule_run_id = schedule_run_id
        session.queue.append(first)
        session.saved_queue.extend(ids[1:])
        try:
            await self.play(session)
        except Exception:
            await self.stop(session)
            raise
        return self.status(duid)

    async def produce(self, session):
        try:
            while session.state != "stopped":
                if len(session.queue) >= 2:
                    session.changed.clear()
                    await session.changed.wait()
                    continue
                session.generating = True
                # Keep the GPU lock until the worker acknowledges cancellation.
                try:
                    async with self.gpu:
                        if session.state == "stopped":
                            break
                        prompt, version = session.prompt, session.style_revision
                        path, elapsed = await asyncio.to_thread(self.engine.generate, prompt, session.duration, session.stopped)
                except Exception:
                    session.generating = False
                    if session.stopped.is_set():
                        break
                    if session.radio and (session.current or session.queue) and session.state != "stopped":
                        session.error = "Не удалось создать следующий трек. Продолжаем готовую музыку и повторим попытку."
                        log.warning("Radio generation failed; retrying in 30 seconds")
                        session.changed.clear()
                        try:
                            await asyncio.wait_for(session.changed.wait(), 30)
                        except asyncio.TimeoutError:
                            pass
                        continue
                    raise
                session.generating = False
                if session.state == "stopped":
                    path.unlink(missing_ok=True)
                    break
                if version != session.style_revision:
                    path.unlink(missing_ok=True)
                    continue
                session.queue.append(Clip(path, prompt, session.duration, path.stem))
                session.error = None
                session.generated += 1
                session.generation_seconds = elapsed
                session.changed.set()
                if session.generated == 1:
                    await self.play(session)
                if not session.radio:
                    break
        except Exception as error:
            if session.state == "stopped":
                return
            log.error("Generation/playback failed: %s", type(error).__name__)
            session.error = "Не удалось создать или включить музыку. Проверьте журнал Stable Audio и подключение колонки."
            session.state = "error"
            session.changed.set()
        finally:
            session.generating = False

    async def stop(self, session):
        async with session.commands:
            previous = session.state
            session.state = "stopped"
            session.stopped.set()
            session.revision += 1
            session.changed.set()
            # Closing an occurrence's own paced stream drains at most one
            # second of buffered music. A player-wide stop could silence a
            # different source selected since this stream was started.
            if not session.schedule_run_id and previous in ("playing", "buffering"):
                try:
                    await self.push(session, "audio_stop", {})
                except (httpx.HTTPError, RuntimeError):
                    # Cancellation still completes when the station is offline.
                    session.error = "Генерация остановлена. Колонка не подтвердила команду остановки."
        for clip in session.queue:
            clip.path.unlink(missing_ok=True)
        session.queue.clear()
        if session.current:
            session.current.path.unlink(missing_ok=True)
            session.current = None
        session.saved_queue.clear()
        if session.section:
            session.section.unlink(missing_ok=True)
            session.section = None

    async def advance(self, session, revision, listener):
        async with session.commands:
            if session.revision != revision or session.listener != listener or session.state != "playing":
                return False
            previous = session.current
            while not session.queue and session.saved_queue:
                track_id = session.saved_queue.popleft()
                try:
                    session.queue.append(self.library.materialize(session.duid, track_id))
                except HTTPException as exc:
                    if exc.status_code != 404:
                        raise
            repeating = not session.queue
            clip = session.queue[0] if session.queue else (previous if session.radio else None)
            if not clip:
                session.state = "finished"
                return False
            if session.radio:
                section = await render_section(previous, clip)
                if session.section:
                    session.section.unlink(missing_ok=True)
                session.section = section
            if not repeating:
                session.current = session.queue.popleft()
                if previous:
                    previous.path.unlink(missing_ok=True)
            session.offset = 0
            session.repeating = repeating
            session.changed.set()
            return True

    async def stream(self, session, revision):
        listener = secrets.token_hex(8)
        async with session.commands:
            if revision != session.revision or session.state not in ("buffering", "playing", "paused"):
                return
            session.listener = listener
            session.state = "playing"
        started = time.monotonic()
        sent = 0
        try:
            while session.state == "playing" and revision == session.revision and listener == session.listener:
                source_path = session.section or (session.current and session.current.path)
                if source_path is None or session.offset >= source_path.stat().st_size:
                    if not await self.advance(session, revision, listener):
                        return
                    source_path = session.section or session.current.path
                with source_path.open("rb") as source:
                    source.seek(session.offset)
                    while chunk := source.read(4800):
                        if session.state != "playing" or revision != session.revision or listener != session.listener:
                            return
                        session.offset += len(chunk)
                        yield chunk
                        sent += len(chunk)
                        # One clock for the entire connection: read-ahead must
                        # not grow by another second at every track boundary.
                        await asyncio.sleep(max(0, sent / 24000 - (time.monotonic() - started) - 1))
        except Exception:
            if session.revision == revision and session.listener == listener:
                session.state = "error"
                session.error = "Не удалось подготовить переход или прочитать трек."
            log.exception("Generated music streaming failed")
        finally:
            if session.listener == listener:
                session.listener = None
                if session.state == "playing":
                    session.state = "paused"


@asynccontextmanager
async def lifespan(app):
    DATA.mkdir(parents=True, exist_ok=True)
    # Sessions are deliberately not auto-resumed after a service restart.
    for pattern in ("*.mp3", "*.wav"):
        for path in DATA.glob(pattern):
            path.unlink()
    app.state.bridge = Bridge()
    load = asyncio.create_task(app.state.bridge.load())
    yield
    for session in app.state.bridge.sessions.values():
        session.state = "stopped"
        session.stopped.set()
        session.changed.set()
    tasks = [s.task for s in app.state.bridge.sessions.values() if s.task]
    await asyncio.gather(load, *tasks, return_exceptions=True)
    await app.state.bridge.client.aclose()
    app.state.bridge.library.db.close()


app = FastAPI(lifespan=lifespan)


@app.middleware("http")
async def authenticate(request, call_next):
    if (request.url.path in ("/functions", "/state") or request.url.path.startswith("/library/")) and BRIDGE_TOKEN:
        if not secrets.compare_digest(request.query_params.get("token", ""), BRIDGE_TOKEN):
            from fastapi.responses import JSONResponse
            return JSONResponse({"error": "Unauthorized"}, status_code=401)
    return await call_next(request)


def device(body):
    duid = body.get("metadata", {}).get("deviceId")
    if not isinstance(duid, str) or not 1 <= len(duid) <= 256:
        raise HTTPException(422, "Не указана колонка")
    return duid


@app.get("/health")
async def health(request: Request):
    bridge = request.app.state.bridge
    return {"ready": bridge.ready, "error": bridge.error}


@app.get("/functions")
async def functions():
    prompt = {"type": "string", "description": "Music description in English: genre, mood, instruments, tempo. Translate the user's request into English."}
    duration = {"type": "integer", "minimum": 10, "maximum": 120, "description": "Track duration in seconds"}
    specs = {
        "generate_music": ("Create original music with Stable Audio and play it on this speaker when ready. Use for requests to generate/compose music, not to find existing songs. Return immediately; report preparation, never claim it is already playing. Do not cache.", {"prompt": prompt, "duration": duration}),
        "start_music_radio": ("Start an AI radio when the user wants a continuous stream of newly generated music. For an unspecified radio request, use context or clarify the source first. Translate the desired style into English. Report preparation, not immediate playback. Do not cache.", {"prompt": prompt, "duration": duration}),
        "stop_music_radio": ("Stop generated music/radio and cancel pending generation on this speaker. Do not cache.", {}),
        "generated_music_status": ("Read the current generated music/radio status on this speaker. Do not cache.", {}),
        "pause_generated_music": ("Pause Stable Audio music/radio on this speaker. Do not cache.", {}),
        "resume_generated_music": ("Resume prepared Stable Audio music/radio on this speaker. Do not cache.", {}),
    }
    label = {"type": "string", "description": "Human-readable name"}
    track = {"type": "string", "description": "Exact saved track title or track ID from generated_music_library"}
    specs.update({
        "generated_music_library": ("List this speaker's saved tracks, playlists and radio styles. Do not cache.", {}),
        "save_generated_track": ("Keep the current generated track under a title for later playback.", {"title": label}),
        "play_generated_track": ("Play a saved generated track on this speaker.", {"track": track}),
        "play_generated_playlist": ("Play the saved playlist's generated tracks in order.", {"playlist": label}),
        "add_generated_to_playlist": ("Add a saved track to a named playlist, creating the playlist if needed.", {"track": track, "playlist": label}),
        "remove_generated_from_playlist": ("Remove one track from a playlist while keeping the saved track.", {"track": track, "playlist": label}),
        "delete_generated_track": ("Permanently remove a saved track on explicit request.", {"track": track}),
        "save_radio_style": ("Save the supplied music prompt under a reusable name.", {"name": label, "prompt": prompt}),
        "delete_radio_style": ("Forget a saved radio style on explicit request.", {"name": label}),
        "change_music_radio_style": ("Change the style of the next tracks on the running radio without interrupting playback. Supply the complete revised music prompt in English.", {"prompt": prompt}),
    })
    return {name: {"description": description, "arguments": arguments, "hasResponse": True}
            for name, (description, arguments) in specs.items()}


@app.patch("/functions")
async def call(request: Request):
    body = await request.json()
    duid = device(body)
    bridge = request.app.state.bridge
    name = body.get("name")
    arguments = body.get("arguments", {})
    if not isinstance(arguments, dict):
        raise HTTPException(422, "Некорректные параметры")
    if name == "generated_music_status":
        return bridge.status(duid)
    async with bridge.commands.setdefault(duid, asyncio.Lock()):
        try:
            return await command(bridge, duid, name, arguments)
        except HTTPException as error:
            # The remote-functions protocol conveys tool results in the response body.
            return {"duid": duid, "ok": False, "error": error.detail, "status_code": error.status_code}


async def command(bridge, duid, name, arguments):
    if name in ("generate_music", "start_music_radio"):
        return await bridge.start(duid, arguments, name == "start_music_radio")
    session = bridge.sessions.get(duid)
    if name == "generated_music_library":
        return bridge.library.snapshot(duid)
    if name in ("play_generated_track", "play_generated_playlist"):
        key = "track" if name == "play_generated_track" else "playlist"
        return await bridge.play_library(duid, {key: text(arguments.get(key), "Название")})
    if name == "change_music_radio_style":
        if not session or not session.radio or session.state not in ("preparing", "playing", "buffering", "paused"):
            raise HTTPException(409, "Радио не запущено")
        prompt = text(arguments.get("prompt"), "Описание", 1000)
        async with session.commands:
            if prompt != session.prompt:
                session.prompt = prompt
                session.style_revision += 1
                # A buffering listener has already been promised its first clip.
                # Keep it while replacing the remaining queued tracks.
                initial = session.queue.popleft() if not session.current and session.queue else None
                for clip in session.queue:
                    clip.path.unlink(missing_ok=True)
                session.queue.clear()
                if initial:
                    session.queue.append(initial)
                session.changed.set()
        return bridge.status(duid)
    if name == "save_generated_track":
        clip = session and (session.current or next(iter(session.queue), None))
        if clip is None:
            raise HTTPException(409, "Нет готового трека")
        if arguments.get("expected_id", clip.id) != clip.id:
            raise HTTPException(409, "Трек уже сменился")
        bridge.library.save(duid, clip, arguments.get("title"))
    elif name in ("add_generated_to_playlist", "remove_generated_from_playlist"):
        bridge.library.change_playlist(duid, text(arguments.get("track"), "Трек"), arguments.get("playlist"),
                                       name == "remove_generated_from_playlist")
    elif name == "save_radio_style":
        bridge.library.save_style(duid, arguments.get("name"), arguments.get("prompt"))
    elif name == "delete_radio_style":
        bridge.library.forget(duid, style=arguments.get("name"))
    elif name == "delete_generated_track":
        bridge.library.forget(duid, track=text(arguments.get("track"), "Трек"))
    else:
        return await transport(bridge, duid, name, session)
    bridge.library_revisions[duid] = bridge.library_revisions.get(duid, 0) + 1
    return bridge.status(duid)


async def transport(bridge, duid, name, session):
    if name == "stop_music_radio":
        if session:
            await bridge.stop(session)
    elif name == "pause_generated_music":
        if session:
            async with session.commands:
                if session.state in ("playing", "buffering"):
                    session.state = "paused"
                    session.revision += 1
                    await bridge.push(session, "audio_stop", {})
    elif name == "resume_generated_music":
        if not session or session.state not in ("paused", "finished") or not (session.current or session.queue):
            raise HTTPException(409, "Нет готовой музыки для воспроизведения")
        if session.state == "finished":
            session.offset = 0
            session.schedule_run_id = None
        await bridge.play(session)
    else:
        raise HTTPException(422, "Неизвестная команда")
    return bridge.status(duid)


@app.post("/state")
async def state(request: Request):
    body = await request.json()
    status = request.app.state.bridge.status(device(body))
    return {"generated_music": {"description": "Stable Audio music and endless radio on this speaker", "value": status}}


@app.get("/library/{track_id}.mp3")
async def download(track_id: str, duid: str, request: Request):
    audio = request.app.state.bridge.library.audio(duid, track_id)
    return Response(audio, media_type="audio/mpeg", headers={"Cache-Control": "no-store"})


@app.post("/library/schedule")
async def schedule(duid: str, request: Request):
    body = await request.json()
    run_id = text(body.get("run_id"), "Идентификатор события", 64)
    bridge = request.app.state.bridge
    async with bridge.commands.setdefault(duid, asyncio.Lock()):
        session = bridge.sessions.get(duid)
        if body.get("action") == "schedule_status":
            phase = "ended"
            if session and session.schedule_run_id == run_id:
                if session.state == "playing":
                    phase = "playing"
                elif session.state == "buffering":
                    phase = "starting"
            return {"duid": duid, "phase": phase}
        if body.get("action") == "schedule_stop":
            if session and session.schedule_run_id == run_id and session.state in ("playing", "buffering", "paused"):
                await bridge.stop(session)
            return {"duid": duid, "stopped": True}
        if body.get("action") != "schedule_play":
            raise HTTPException(422, "Неизвестная команда расписания")
        if session and session.schedule_run_id == run_id:
            # A retry acknowledges the original occurrence, even after it ended.
            return {"duid": duid, "started": True}
        try:
            await bridge.play_library(duid, {"track": body.get("track_id")}, schedule_run_id=run_id)
        except HTTPException as exc:
            # Validation, library lookup and station availability are checked
            # before audio_play is dispatched. Transport failures are ambiguous.
            return {"duid": duid, "started": False, "error": exc.detail}
        return {"duid": duid, "started": True}


@app.get("/stream/{session_id}.mp3")
async def stream(session_id: str, request: Request, v: int):
    bridge = request.app.state.bridge
    session = next((s for s in bridge.sessions.values() if s.id == session_id), None)
    if not session or v != session.revision or session.state not in ("buffering", "playing", "paused"):
        raise HTTPException(404, "Поток завершён")
    return StreamingResponse(bridge.stream(session, v), media_type="audio/mpeg", headers={"Cache-Control": "no-store", "Accept-Ranges": "none"})
