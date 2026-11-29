//! ffmpeg-based audio transcoding: PCM -> OGG/Opus (streaming, for TTS),
//! MP3, WAV or PCM at another rate -> PCM (streaming, for TTS answers to
//! decode), OGG/Opus -> PCM (streaming, for gigastt) and OGG/Opus -> WAV (for
//! STT providers that reject Opus).

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const FFMPEG_TIMEOUT_MS: u64 = 30_000;

fn spawn_ffmpeg(arguments: &[String]) -> Result<Child> {
    Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("failed to spawn ffmpeg (is it installed?)")
}

fn pcm_to_ogg_arguments(sample_rate: u32) -> Vec<String> {
    [
        "-f", "s16le", "-ar", &sample_rate.to_string(), "-ac", "1", "-i", "pipe:0",
        "-c:a", "libopus", "-b:a", "32k", "-application", "voip",
        // one 20 ms Opus packet per OGG page: by default the muxer holds the
        // audio pages of a short phrase until its PCM ends, so nothing could
        // play while it is still being synthesized
        "-page_duration", "20000",
        "-flush_packets", "1", "-f", "ogg", "pipe:1",
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

/// Containers used by station capture and Telegram voice notes.
#[derive(Clone, Copy)]
pub(crate) enum VoiceFormat {
    Ogg,
    Mp3,
    M4a,
}

impl VoiceFormat {
    pub(crate) fn detect(data: &[u8]) -> Option<Self> {
        if data.starts_with(b"OggS") {
            Some(Self::Ogg)
        } else if data.get(4..8) == Some(b"ftyp") {
            Some(Self::M4a)
        } else if data.starts_with(b"ID3")
            || (data.first() == Some(&0xff) && data.get(1).is_some_and(|b| b & 0xe0 == 0xe0))
        {
            Some(Self::Mp3)
        } else {
            None
        }
    }
}

fn voice_input_arguments(format: VoiceFormat) -> Vec<String> {
    match format {
        VoiceFormat::Ogg => vec!["-protocol_whitelist", "pipe", "-f", "ogg", "-i", "pipe:0"],
        VoiceFormat::Mp3 => vec!["-protocol_whitelist", "pipe", "-f", "mp3", "-i", "pipe:0"],
        // M4A may store the sample index after the audio. Allow ffmpeg to seek back
        // over the size-limited upload after reading that index.
        VoiceFormat::M4a => vec![
            "-protocol_whitelist", "cache,pipe", "-read_ahead_limit", "-1",
            "-f", "mov", "-i", "cache:pipe:0",
        ],
    }.into_iter().map(str::to_owned).collect()
}

/// Encode the recorded voice for the station's native Opus speech channel.
pub(crate) async fn voice_for_station(data: &[u8], format: VoiceFormat, seconds: u32) -> Result<Vec<u8>> {
    let mut args = voice_input_arguments(format);
    args.extend([
        "-t", &seconds.to_string(), "-map", "0:a:0", "-vn", "-map_metadata", "-1",
        "-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "32k",
        "-vbr", "off", "-application", "voip", "-f", "ogg", "pipe:1",
    ].into_iter().map(str::to_owned));
    let encoded = run_buffered(&args, data).await?;
    anyhow::ensure!(encoded.starts_with(b"OggS") && encoded.len() > 160, "empty voice recording");
    Ok(encoded)
}

/// Synthesized speech to decode
#[derive(Clone, Copy, Debug)]
pub enum Encoded {
    Mp3,
    Wav,
    /// mono PCM16 at a rate
    Pcm(u32),
}

/// Encoded speech -> mono PCM16 at `sample_rate`, decoded as it arrives.
/// MP3 and WAV tell their own rate. Without the probing limits ffmpeg reads
/// ~1.4 s of a piped MP3 before it decodes anything; its MP3 demuxer still
/// takes 1024-byte packets (64 ms at 128 kbit/s)
fn decode_arguments(input: Encoded, sample_rate: u32) -> Vec<String> {
    let mut arguments: Vec<String> = match input {
        Encoded::Mp3 => vec!["-probesize", "32", "-analyzeduration", "0", "-f", "mp3"],
        Encoded::Wav => vec!["-probesize", "32", "-analyzeduration", "0", "-f", "wav"],
        Encoded::Pcm(rate) => return pcm_resample_arguments(rate, sample_rate),
    }
    .into_iter()
    .map(ToString::to_string)
    .collect();
    arguments.extend(
        ["-i", "pipe:0", "-f", "s16le", "-ar", &sample_rate.to_string(), "-ac", "1", "pipe:1"].iter().map(ToString::to_string),
    );
    arguments
}

fn pcm_resample_arguments(rate: u32, sample_rate: u32) -> Vec<String> {
    [
        "-f", "s16le", "-ar", &rate.to_string(), "-ac", "1", "-i", "pipe:0",
        "-f", "s16le", "-ar", &sample_rate.to_string(), "-ac", "1", "pipe:1",
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

/// Decodes an OGG/Opus utterance into a 16 kHz mono 16-bit WAV file — the
/// input every speech recognition provider accepts
pub async fn ogg_to_wav(ogg: &[u8]) -> Result<Vec<u8>> {
    let arguments = ["-i", "pipe:0", "-f", "s16le", "-ar", "16000", "-ac", "1", "pipe:1"]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let pcm = run_buffered(&arguments, ogg).await?;

    Ok(pcm_to_wav(&pcm, 16_000))
}

/// Wraps 16-bit little-endian mono PCM for playback in a WAV player.
pub fn pcm_to_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let mut wav = wav_header(pcm.len(), sample_rate);
    wav.extend_from_slice(pcm);
    wav
}

fn wav_header(data_length: usize, sample_rate: u32) -> Vec<u8> {
    let byte_rate = sample_rate * 2;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&((36 + data_length) as u32).to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes()); // PCM
    header.extend_from_slice(&1u16.to_le_bytes()); // mono
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes()); // 16-bit
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&(data_length as u32).to_le_bytes());
    header
}

async fn run_buffered(arguments: &[String], input: &[u8]) -> Result<Vec<u8>> {
let mut child = spawn_ffmpeg(arguments)?;
    let mut stdin = child.stdin.take().context("ffmpeg stdin")?;
    let mut stdout = child.stdout.take().context("ffmpeg stdout")?;
    let mut output = Vec::new();

    let write = async {
        stdin.write_all(input).await?;
        // ChildStdin::shutdown is a no-op; dropping the handle closes the pipe
        drop(stdin);
        Ok::<(), anyhow::Error>(())
    };
    let read = async {
        let mut buffer = vec![0; 16_384];
        loop {
            let read = stdout.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..read]);
        }
        Ok::<(), anyhow::Error>(())
    };

let result = tokio::time::timeout(Duration::from_millis(FFMPEG_TIMEOUT_MS), async {
        let (write_result, read_result) = tokio::join!(write, read);
        let status = child.wait().await.context("waiting for ffmpeg")?;
        if !status.success() {
            bail!("ffmpeg failed with status {status}");
        }
        write_result?;
        read_result?;
        Ok(())
    })
    .await;

    match result {
        Ok(inner) => inner,
        Err(_) => {
            let _ = child.kill().await;
            bail!("ffmpeg timed out after {FFMPEG_TIMEOUT_MS}ms")
        }
    }?;

    Ok(output)
}

/// A streaming ffmpeg driven by its owner: data goes into `input` and comes
/// out of `output` as soon as it is transcoded. Dropping it kills ffmpeg
pub struct Transcoder {
    child: Child,
}

impl Transcoder {
    /// Signed 16-bit little-endian mono PCM in, OGG/Opus pages out
    pub fn pcm_to_ogg(sample_rate: u32) -> Result<(Self, ChildStdin, ChildStdout)> {
        Self::spawn(&pcm_to_ogg_arguments(sample_rate))
    }

    /// Decode a voice recording to GigaAM's 16 kHz mono PCM16.
    pub(crate) fn voice_to_pcm(
        format: VoiceFormat,
        max_seconds: Option<u32>,
    ) -> Result<(Self, ChildStdin, ChildStdout)> {
        let mut args = voice_input_arguments(format);
        if let Some(seconds) = max_seconds {
            args.extend(["-t".into(), seconds.to_string()]);
        }
        args.extend(
            ["-vn", "-f", "s16le", "-ar", "16000", "-ac", "1", "pipe:1"]
                .into_iter()
                .map(str::to_owned),
        );
        Self::spawn(&args)
    }

    /// One synthesized answer in, mono PCM16 at `sample_rate` out
    pub fn decode_to_pcm(input: Encoded, sample_rate: u32) -> Result<(Self, ChildStdin, ChildStdout)> {
        Self::spawn(&decode_arguments(input, sample_rate))
    }

    fn spawn(arguments: &[String]) -> Result<(Self, ChildStdin, ChildStdout)> {
        let mut child = spawn_ffmpeg(arguments)?;
        let input = child.stdin.take().context("ffmpeg stdin")?;
        let output = child.stdout.take().context("ffmpeg stdout")?;
        Ok((Self { child }, input, output))
    }

    /// Waits for ffmpeg to exit once its input is closed and its output drained
    pub async fn finish(mut self) -> Result<()> {
        let status = self.child.wait().await.context("waiting for ffmpeg")?;
        if !status.success() {
            bail!("ffmpeg transcode failed with status {status}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn decodes_ogg_to_valid_wav() {
        let ogg = generate_silence_ogg().await;
        let wav = ogg_to_wav(&ogg).await.unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert!(wav.len() > 44);
    }

    /// ffmpeg generates a short silent OGG/Opus buffer
    async fn generate_silence_ogg() -> Vec<u8> {
        let arguments = [
            "-f", "lavfi", "-i", "anullsrc=r=16000:cl=mono", "-t", "0.3",
            "-c:a", "libopus", "-f", "ogg", "pipe:1",
        ]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
        run_buffered(&arguments, &[]).await.unwrap()
    }
}
