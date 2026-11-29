"""Prepare independently resumable MP3 sections with a 1.5 s overlap on radio."""
import asyncio
import secrets

OVERLAP = 1.5


async def render_section(previous, clip):
    # Keep the last overlap of each original for the start of the next section.
    # Both the first pass and repeats use the same duration/pacing rules.
    end = clip.duration - OVERLAP
    args = ["ffmpeg", "-nostdin", "-v", "error", "-y"]
    if previous:
        args += ["-ss", str(previous.duration - OVERLAP), "-i", str(previous.path), "-i", str(clip.path),
                 "-filter_complex", f"[0:a]apad,atrim=duration={OVERLAP}[tail];"
                                    f"[1:a]atrim=duration={end}[body];"
                                    f"[tail][body]acrossfade=d={OVERLAP}:c1=qsin:c2=qsin"]
    else:
        args += ["-i", str(clip.path), "-t", str(end)]
    output = clip.path.parent / f"{secrets.token_hex(16)}.mp3"
    args += ["-c:a", "libmp3lame", "-b:a", "192k", "-ar", "44100", "-ac", "2",
             "-write_xing", "0", "-id3v2_version", "0", "-map_metadata", "-1", str(output)]
    process = await asyncio.create_subprocess_exec(*args, stderr=asyncio.subprocess.PIPE)
    try:
        _, error = await asyncio.wait_for(process.communicate(), timeout=60)
        if process.returncode:
            raise RuntimeError(error.decode(errors="replace")[:500])
    except BaseException:
        if process.returncode is None:
            process.kill()
            await process.wait()
        output.unlink(missing_ok=True)
        raise
    return output
