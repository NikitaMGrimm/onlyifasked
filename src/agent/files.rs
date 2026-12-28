//! All paths from the model use slash-separated names relative to a pinned
//! directory. Never re-open a checked path with ambient filesystem access.
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use serde::Serialize;

use crate::config::Config;
use crate::model::Part;
use crate::ports::{PortError, PortResult};

pub(crate) const TEXT_BYTES: usize = 4 * 1024 * 1024;
const LINE_BYTES: usize = 4096;
const IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 8192;
const MAX_ENTRIES: usize = 32768;
const SEARCH_BYTES: usize = 64 * 1024 * 1024;
const MAX_PATH: usize = 512;

pub(crate) struct Files {
    roots: Vec<(&'static str, Dir)>,
    pub knowledge: Vec<String>,
    pub attachments: Vec<String>,
}

pub(crate) fn component(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && !name.contains(['\\', ':'])
        && !name.contains(char::is_control)
}

fn root(path: &Path) -> io::Result<Dir> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    Dir::open_ambient_dir(parent, ambient_authority())?.open_dir_nofollow(name)
}

#[derive(Default)]
struct Listing {
    files: Vec<String>,
    warnings: Vec<String>,
    inspected: usize,
}

impl Listing {
    fn new(dir: &Dir, prefix: &str) -> PortResult<Self> {
        let mut list = Self::default();
        list.walk(dir, prefix, 16).map_err(|_| PortError::Denied)?;
        list.files.sort_unstable();
        Ok(list)
    }

    fn walk(&mut self, dir: &Dir, prefix: &str, depth: usize) -> io::Result<()> {
        // Never take an arbitrary filesystem-order subset of an oversize directory.
        let mut entries = Vec::new();
        for entry in dir.entries()? {
            if self.inspected == MAX_ENTRIES {
                self.warnings.push(format!(
                    "{prefix}: directory exceeds {MAX_ENTRIES} entry budget"
                ));
                return Ok(());
            }
            self.inspected += 1;
            let entry = entry?;
            entries.push((entry.file_name(), entry));
        }
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (name, entry) in entries {
            if self.files.len() == MAX_FILES {
                self.warnings.push(format!(
                    "{prefix}: remaining entries exceed {MAX_FILES} file limit"
                ));
                break;
            }
            let Ok(name) = name.into_string() else {
                self.warnings.push(format!("{prefix}: non-UTF-8 name"));
                continue;
            };
            let path = format!("{prefix}/{name}");
            let reason = if !component(&name) || path.len() > MAX_PATH {
                "hidden or invalid path"
            } else {
                match entry.file_type() {
                    Ok(kind) if kind.is_file() => {
                        self.files.push(path);
                        continue;
                    }
                    Ok(kind) if kind.is_dir() && depth == 0 => "directory too deep",
                    Ok(kind) if kind.is_dir() => {
                        if let Ok(child) = dir.open_dir_nofollow(name)
                            && self.walk(&child, &path, depth - 1).is_ok()
                        {
                            continue;
                        }
                        "unreadable directory"
                    }
                    Ok(_) => "link or special file",
                    Err(_) => "unreadable entry",
                }
            };
            self.warnings.push(format!("{path:?}: {reason}"));
        }
        Ok(())
    }
}

impl Files {
    pub fn open(config: &Config, attachments: Option<&Path>) -> PortResult<Self> {
        let docs = root(&config.knowledge).map_err(|_| PortError::Denied)?;
        let knowledge = Listing::new(&docs, "knowledge")?.files;
        let mut roots = vec![("knowledge", docs)];
        if let Some(path) = &config.sources {
            roots.push(("sources", root(path).map_err(|_| PortError::Denied)?));
        }
        let attachments = if let Some(path) = attachments {
            let dir = root(path).map_err(|_| PortError::Denied)?;
            let names = Listing::new(&dir, "attachments")?.files;
            roots.push(("attachments", dir));
            names
        } else {
            Vec::new()
        };
        Ok(Self {
            roots,
            knowledge,
            attachments,
        })
    }

    fn bytes(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        let denied = io::ErrorKind::PermissionDenied;
        if path.len() > MAX_PATH || !path.split('/').all(component) {
            return Err(denied.into());
        }
        let (prefix, rest) = path.split_once('/').ok_or(denied)?;
        let (_, root) = self
            .roots
            .iter()
            .find(|(name, _)| *name == prefix)
            .ok_or(denied)?;
        let (dir, name) = parent(root, rest)?;
        bytes(&dir, name, limit)
    }

    fn text(&self, path: &str, remaining: Option<&mut usize>) -> Result<String, &'static str> {
        let limit = remaining
            .as_deref()
            .copied()
            .unwrap_or(TEXT_BYTES)
            .min(TEXT_BYTES);
        let bytes = self
            .bytes(path, limit)
            .map_err(|error| match error.kind() {
                io::ErrorKind::FileTooLarge if limit < TEXT_BYTES => {
                    "exceeds remaining search budget"
                }
                io::ErrorKind::FileTooLarge => "larger than 4 MiB",
                _ => "unreadable file or link",
            })?;
        if let Some(remaining) = remaining {
            *remaining -= bytes.len();
        }
        let text = String::from_utf8(bytes).map_err(|_| "invalid UTF-8")?;
        if text
            .bytes()
            .any(|b| b.is_ascii_control() && !b.is_ascii_whitespace() && b != 0x1b)
        {
            return Err("binary data");
        }
        if text.trim().is_empty() {
            return Err("empty file");
        }
        Ok(text)
    }

    // Preflight visits the same files in the same order and with the same
    // byte budget as search, without doing the query work.
    pub(crate) fn scan(
        &self,
        deadline: Option<Instant>,
        mut visit: impl FnMut(&str, &str) -> PortResult<()>,
    ) -> PortResult<Vec<String>> {
        let mut warnings = Vec::new();
        let mut remaining = SEARCH_BYTES;
        for (root, dir) in &self.roots {
            let listing = Listing::new(dir, root)?;
            warnings.extend(listing.warnings);
            for path in listing.files {
                if deadline.is_some_and(|d| Instant::now() > d) {
                    return Err(PortError::Timeout);
                }
                match self.text(&path, Some(&mut remaining)) {
                    Ok(text) => visit(&path, &text)?,
                    Err(reason) => warnings.push(format!("{path:?}: {reason}")),
                }
            }
        }
        Ok(warnings)
    }

    pub fn check(&self) -> PortResult<(usize, Vec<String>)> {
        let mut knowledge = 0;
        let warnings = self.scan(None, |path, _| {
            if path.starts_with("knowledge/") {
                knowledge += 1;
            }
            Ok(())
        })?;
        Ok((knowledge, warnings))
    }

    pub fn source(&self, path: &str) -> Option<String> {
        if !is_source(path) {
            return None;
        }
        self.text(path, None).ok()
    }

    pub fn read(&self, path: &str, from_line: usize, lines: usize) -> PortResult<String> {
        if from_line == 0 || !(1..=100).contains(&lines) {
            return Err(PortError::Invalid);
        }
        let text = self.text(path, None).map_err(|_| PortError::Denied)?;
        let mut result = String::new();
        for line in text.lines().skip(from_line - 1).take(lines) {
            let room = LINE_BYTES.min(8192 - result.len());
            if room < 5 {
                break;
            }
            if line.len() >= room {
                let mut end = room - 4;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                result.push_str(&line[..end]);
                result.push('…');
            } else {
                result.push_str(line);
            }
            result.push('\n');
        }
        if result.trim().is_empty() {
            return Err(PortError::Invalid);
        }
        Ok(result)
    }

    pub(super) fn search(&self, query: &str) -> PortResult<Vec<Hit>> {
        if query.trim().is_empty() || query.len() > 200 {
            return Err(PortError::Invalid);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let query = query.trim().to_lowercase();
        let words: Vec<_> = query.split_whitespace().take(8).collect();
        let mut hits = Vec::new();
        self.scan(Some(deadline), |path, text| {
            let folded = text.to_lowercase();
            // Skip most files without allocating a lowercase copy per line.
            if !words.iter().any(|word| folded.contains(word)) {
                return Ok(());
            }
            let mut best = 0;
            let mut hit = None;
            for (i, (line, lower)) in text.lines().zip(folded.lines()).enumerate() {
                if i % 1024 == 0 && Instant::now() > deadline {
                    return Err(PortError::Timeout);
                }
                let score = if lower.contains(&query) {
                    10
                } else {
                    words.iter().filter(|w| lower.contains(**w)).count()
                };
                if score > best {
                    best = score;
                    let at = lower
                        .find(&query)
                        .or_else(|| words.iter().filter_map(|word| lower.find(word)).min())
                        .unwrap_or_default();
                    let start = lower[..at].chars().count().saturating_sub(40);
                    hit = Some(Hit {
                        path: path.into(),
                        line: i + 1,
                        excerpt: line.chars().skip(start).take(200).collect(),
                        score,
                    });
                    if score == 10 {
                        break;
                    }
                }
            }
            if let Some(hit) = hit {
                hits.push(hit);
            }
            Ok(())
        })?;
        if Instant::now() > deadline {
            return Err(PortError::Timeout);
        }
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.score));
        hits.truncate(10);
        Ok(hits)
    }

    pub fn images(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        for path in self.attachments.iter().take(8) {
            let Ok(data) = self.bytes(path, IMAGE_BYTES) else {
                continue;
            };
            let media_type = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                "image/png"
            } else if data.starts_with(b"\xff\xd8\xff") {
                "image/jpeg"
            } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
                "image/gif"
            } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
                "image/webp"
            } else {
                continue;
            };
            parts.push(Part::Image {
                media_type: media_type.into(),
                data,
            });
            if parts.len() == 3 {
                break;
            }
        }
        parts
    }
}

pub(super) fn is_source(path: &str) -> bool {
    path.starts_with("knowledge/") || path.starts_with("sources/")
}

#[derive(Serialize)]
pub(super) struct Hit {
    path: String,
    line: usize,
    excerpt: String,
    #[serde(skip)]
    score: usize,
}

pub(crate) fn parent<'a>(root: &Dir, path: &'a str) -> io::Result<(Dir, &'a str)> {
    if path.len() > MAX_PATH || !path.split('/').all(component) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut dir = root.try_clone()?;
    let mut components = path.split('/');
    let name = components.next_back().unwrap();
    for component in components {
        dir = dir.open_dir_nofollow(component)?;
    }
    Ok((dir, name))
}

pub(crate) fn bytes(dir: &Dir, name: &str, limit: usize) -> io::Result<Vec<u8>> {
    let denied = io::ErrorKind::PermissionDenied;
    let before = dir.symlink_metadata(name)?;
    if before.len() > limit as u64 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if !before.is_file() || before.nlink() != 1 {
        return Err(denied.into());
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    // A FIFO swapped in after stat must never block the worker.
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        use rustix::fs::OFlags;
        options.custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32);
    }
    let file = dir.open_with(name, &options)?;
    let after = file.metadata()?;
    if !after.is_file()
        || after.nlink() != 1
        || (before.dev(), before.ino()) != (after.dev(), after.ino())
    {
        return Err(denied.into());
    }
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(denied.into());
    }
    Ok(data)
}
