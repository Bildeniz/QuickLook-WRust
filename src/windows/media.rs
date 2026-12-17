//! Read-only tags and playback have separate routes. Only the bundled player
//! gets scripting. All media text is escaped before insertion into its template.
use super::{
    document::escape,
    work::{decode_text, read_prefix},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use lofty::{
    file::{AudioFile, TaggedFileExt},
    tag::{Accessor, ItemKey},
};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Player {
    pub html: String,
    pub path: PathBuf,
    pub mime: &'static str,
    pub len: u64,
}
pub fn mime(path: &Path, b: &[u8]) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "wav" | "wave" => "audio/wav",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "m4a" => "audio/mp4",
        "opus" | "ogg" | "oga" => "audio/ogg",
        "mid" | "midi" => "audio/midi",
        "wma" => "audio/x-ms-wma",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "ogv" => "video/ogg",
        "wmv" => "video/x-ms-wmv",
        _ if b.get(4..8) == Some(b"ftyp") => "video/mp4",
        _ if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") => "audio/wav",
        _ if b.starts_with(b"ID3") => "audio/mpeg",
        _ if b.starts_with(b"fLaC") => "audio/flac",
        _ if b.starts_with(b"OggS") => "audio/ogg",
        _ if b.starts_with(b"\x1a\x45\xdf\xa3") => "video/webm",
        _ => return None,
    })
}
fn sidecar(path: &Path, ext: &str, cancel: &AtomicBool) -> Option<String> {
    let p = path.with_extension(ext);
    let m = p.symlink_metadata().ok()?;
    if !m.is_file() || m.len() > 256 * 1024 {
        return None;
    }
    decode_text(&read_prefix(&p, m.len(), cancel).ok()?, false)
}
pub fn load(
    path: &Path,
    len: u64,
    prefix: &[u8],
    cancel: &AtomicBool,
    play: bool,
) -> (String, Option<Player>) {
    let Some(mime) = mime(path, prefix) else {
        return ("Unknown media type.".into(), None);
    };
    let mut info = format!("Media information\r\n\r\nFormat\t{mime}\r\nSize\t{len} bytes\r\n");
    let mut poster = String::new();
    let mut lyrics = String::new();
    if len < 16 {
        return (format!("{info}\r\nIncomplete media file."), None);
    }
    if !play
        && matches!(mime, "video/mp4" | "audio/mp4" | "video/quicktime")
        && prefix.get(4..8) == Some(b"ftyp")
        && let Ok(f) = std::fs::File::open(path)
        && let Ok(movie) = mp4::Mp4Reader::read_header(std::io::BufReader::new(f), len)
    {
        let mut tracks: Vec<_> = movie.tracks().iter().collect();
        tracks.sort_by_key(|t| *t.0);
        for (id, t) in tracks.into_iter().take(64) {
            let _ = write!(
                info,
                "Track {id}\t{} · {} · {} · {:.2} s\r\n",
                t.track_type().map(|v| v.to_string()).unwrap_or_default(),
                t.media_type().map(|v| v.to_string()).unwrap_or_default(),
                t.language(),
                t.duration().as_secs_f64()
            );
            if t.width() > 0 {
                let _ = write!(info, "Dimensions\t{} × {}\r\n", t.width(), t.height());
            }
        }
    }
    if mime.starts_with("audio/")
        && len <= 128 * 1024 * 1024
        && let Ok(file) = lofty::probe::read_from_path(path)
    {
        let p = file.properties();
        let _ = write!(info, "Duration\t{:.2} s\r\n", p.duration().as_secs_f64());
        for (key, val, unit) in [
            ("Sample rate", p.sample_rate(), "Hz"),
            ("Bit rate", p.overall_bitrate(), "kb/s"),
            ("Channels", p.channels().map(u32::from), ""),
        ] {
            if let Some(v) = val {
                let _ = write!(info, "{key}\t{v} {unit}\r\n");
            }
        }
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            for (key, val) in [
                ("Title", tag.title()),
                ("Artist", tag.artist()),
                ("Album", tag.album()),
            ] {
                if let Some(v) = val {
                    let _ = write!(
                        info,
                        "{key}\t{}\r\n",
                        v.chars().take(256).collect::<String>()
                    );
                }
            }
            if play {
                if let Some(pic) = tag.pictures().first()
                    && pic.data().len() <= 512000
                    && let Ok(fmt @ (image::ImageFormat::Jpeg | image::ImageFormat::Png)) =
                        image::guess_format(pic.data())
                {
                    poster = format!(
                        "data:{};base64,{}",
                        fmt.to_mime_type(),
                        STANDARD.encode(pic.data())
                    );
                }
                if let Some(v) = tag.get_string(ItemKey::Lyrics) {
                    lyrics = v.chars().take(65536).collect();
                }
            }
        }
    }
    if !play || cancel.load(Ordering::Relaxed) {
        return (info, None);
    }
    if let Some(lrc) = sidecar(path, "lrc", cancel) {
        lyrics = lrc;
    }
    let mut captions = String::new();
    if let Some(vtt) = sidecar(path, "vtt", cancel).filter(|s| s.starts_with("WEBVTT")) {
        captions = format!(
            "<track kind=\"subtitles\" label=\"Local subtitles\" default src=\"data:text/vtt;base64,{}\">",
            STANDARD.encode(vtt)
        );
    }
    let html = format!(
        include_str!("player.html"),
        info = escape(&info),
        poster = poster,
        captions = captions,
        lyrics = escape(&lyrics)
    );
    (
        info,
        Some(Player {
            html,
            path: path.to_owned(),
            mime,
            len,
        }),
    )
}
#[test]
fn signatures_and_bad_streams() {
    let p = Path::new("test");
    assert_eq!(mime(p, b"RIFFxxxxWAVE"), Some("audio/wav"));
    assert_eq!(mime(p, b"ABCDftyp"), Some("video/mp4"));
    assert!(mime(p, b"no").is_none());
    assert!(
        load(Path::new("a.mp4"), 2, b"no", &AtomicBool::new(false), true)
            .1
            .is_none()
    );
}

#[test]
fn audio_inspection_is_read_only_and_lyrics_are_escaped() {
    use std::{fs, io::Write};
    let dir = std::env::temp_dir().join(format!("rusty-audio-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("sample.wav");
    let mut audio=b"RIFF\x64\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x40\x1f\x00\x00\x01\x00\x08\x00data\x40\x00\x00\x00".to_vec();
    audio.extend([128; 64]);
    fs::File::create_new(&path)
        .unwrap()
        .write_all(&audio)
        .unwrap();
    let lrc = path.with_extension("lrc");
    fs::write(&lrc, "[00:00.0]</pre><script>oops()</script>").unwrap();
    let cancel = AtomicBool::new(false);
    let (tags, none) = load(&path, audio.len() as u64, &audio, &cancel, false);
    let (_, player) = load(&path, audio.len() as u64, &audio, &cancel, true);
    assert_eq!(fs::read(&path).unwrap(), audio);
    fs::remove_file(path).unwrap();
    fs::remove_file(lrc).unwrap();
    fs::remove_dir(dir).unwrap();
    assert!(none.is_none());
    assert!(tags.contains("8000 Hz"), "{tags}");
    let html = player.unwrap().html;
    assert!(!html.contains("<script>oops()"));
    assert!(html.contains("&lt;script&gt;"));
}
