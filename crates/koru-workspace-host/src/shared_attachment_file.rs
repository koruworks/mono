// SPDX-License-Identifier: MPL-2.0

//! File-type and filename policy for bytes received in a shared workspace.
use crate::shared_download::AttachmentRead;
use koru_ui::media_viewer::ViewerImage;
/// Enough for a WebM EBML header to name its DocType.
pub(crate) const HEADER_BYTES: usize = 64;
const MAX_STEM_BYTES: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenType {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
    Pdf,
    Mp4,
    QuickTime,
    Webm,
}

impl OpenType {
    fn from_mime(mime: Option<&str>) -> Option<Self> {
        let mime = mime?;
        if mime.len() > 128 {
            return None;
        }
        match mime.split(';').next()?.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            "image/bmp" => Some(Self::Bmp),
            "image/tiff" => Some(Self::Tiff),
            "application/pdf" => Some(Self::Pdf),
            "video/mp4" => Some(Self::Mp4),
            "video/quicktime" => Some(Self::QuickTime),
            "video/webm" => Some(Self::Webm),
            _ => None,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Pdf => "pdf",
            Self::Mp4 => "mp4",
            Self::QuickTime => "mov",
            Self::Webm => "webm",
        }
    }

    fn matches(self, header: &[u8]) -> bool {
        match self {
            Self::Png => header.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => header.starts_with(b"\xff\xd8\xff"),
            Self::Gif => header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"),
            Self::Webp => header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP"),
            Self::Bmp => header.starts_with(b"BM") && header.get(6..10) == Some(&[0; 4]),
            Self::Tiff => header.starts_with(b"II*\0") || header.starts_with(b"MM\0*"),
            Self::Pdf => match header.get(..8) {
                Some([b'%', b'P', b'D', b'F', b'-', major, b'.', minor]) => {
                    major.is_ascii_digit() && minor.is_ascii_digit()
                }
                _ => false,
            },
            // An ISO base media file opens with its `ftyp` box: a 32-bit
            // size, the type, then a printable major brand. QuickTime's
            // brand is `qt  `; every other brand is an MP4 family file.
            Self::Mp4 | Self::QuickTime => match header.get(..12) {
                Some([_, _, _, _, b'f', b't', b'y', b'p', brand @ ..]) => {
                    brand.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
                        && (brand == b"qt  ") == (self == Self::QuickTime)
                }
                _ => false,
            },
            // An EBML header whose DocType is `webm`, within the header read.
            Self::Webm => {
                header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
                    && header
                        .windows(7)
                        .any(|w| w == [0x42, 0x82, 0x84, b'w', b'e', b'b', b'm'])
            }
        }
    }

    /// Whether Koru shows this type itself; everything else is handed to
    /// the system's own application.
    pub(crate) fn is_picture(self) -> bool {
        !matches!(self, Self::Pdf | Self::Mp4 | Self::QuickTime | Self::Webm)
    }
}

/// Only fixed raster, PDF and video (MP4, QuickTime, WebM) associations with
/// matching bounded signatures reach the operating system. Executable, script, shortcut and unknown types can
/// still be saved without being handed to an external application.
pub(crate) fn open_type(mime: Option<&str>, header: &[u8]) -> Option<OpenType> {
    OpenType::from_mime(mime).filter(|kind| kind.matches(header))
}

pub(crate) fn safe_filename(title: &str, mime: Option<&str>) -> String {
    filename(title, OpenType::from_mime(mime))
}

pub(crate) fn open_filename(title: &str, kind: OpenType) -> String {
    filename(title, Some(kind))
}

fn filename(title: &str, kind: Option<OpenType>) -> String {
    let extension = kind.map_or("bin", OpenType::extension);
    let mut end = title.len().min(MAX_STEM_BYTES * 2);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    let title = title[..end].trim();
    // Never adopt a title suffix as the extension. Remove a customary suffix
    // when present so "photo.jpg" keeps its natural stem.
    let title = title
        .rsplit_once('.')
        .filter(|(_, suffix)| {
            (1..=8).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map_or(title, |(stem, _)| stem);
    let mut stem = String::new();
    for ch in title.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            )
        {
            continue;
        }
        let ch = if matches!(
            ch,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '.'
        ) {
            '-'
        } else if ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if stem.len() + ch.len_utf8() > MAX_STEM_BYTES {
            break;
        }
        stem.push(ch);
    }
    let stem = stem.trim_matches([' ', '-']);
    let stem = if stem.is_empty() || is_device_name(stem) {
        "attachment"
    } else {
        stem
    };
    format!("{stem}.{extension}")
}

fn is_device_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(
        name.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || name
        .strip_prefix("COM")
        .or_else(|| name.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

use koru_api_client::Client;
use koru_store_core::{Code, DocumentId, Error, Result, WorkspaceId, collaboration::FactId};
use koru_store_wire::AttachmentScope;
use koru_workspace::store::StoreBlobs;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) struct SharedFile {
    pub(crate) blobs: StoreBlobs,
    pub(crate) scope: AttachmentScope,
    pub(crate) read: AttachmentRead,
}

pub(crate) enum PreparedOpen {
    Picture(koru_ui::media_viewer::ViewerImage),
    External(PathBuf),
}

/// The ordinary Store statement distinguishes private files from scoped ones.
/// The attachment route independently verifies the exact owner and hash.
pub(crate) fn locate(
    client: &Client,
    workspace: WorkspaceId,
    file: DocumentId,
    file_hash: impl FnOnce() -> Result<koru_store_core::BlobHash>,
) -> Result<Option<SharedFile>> {
    let reference = client.manifest_ref(workspace)?;
    let Some(sharing) = reference.sharing else {
        return Ok(None);
    };
    let read = if sharing.ended.is_none() {
        AttachmentRead::Member
    } else {
        AttachmentRead::OwnCopy(
            koru_workspace::shared::stated_own_copy_basis(&sharing)
                .ok_or_else(|| Error::bare(Code::Forbidden))?,
        )
    };
    let scope = AttachmentScope {
        workspace,
        document: file,
        genesis: FactId::parse_key(&sharing.genesis).ok_or_else(|| Error::bare(Code::InvalidId))?,
        hash: file_hash()?,
    };
    Ok(Some(SharedFile {
        blobs: StoreBlobs::new(client.clone(), workspace),
        scope,
        read,
    }))
}

impl SharedFile {
    /// Wait on the Store's existing scoped watch, off the event thread. Only
    /// Available means the content hash has been verified and committed.
    pub(crate) fn wait_available(
        &self,
        report: impl Fn(koru_store_wire::AttachmentStatus),
    ) -> Result<()> {
        use koru_store_wire::{AttachmentDemand, AttachmentStatus as S};
        if !matches!(self.read, AttachmentRead::Member) {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + koru_store_wire::ATTACHMENT_TRANSFER_LIFETIME;
        let mut update = self
            .blobs
            .request_attachment(&self.scope, AttachmentDemand::DownloadFile)?;
        loop {
            report(update.status);
            match update.status {
                S::Available { .. } => return Ok(()),
                S::WorkspaceBudget | S::FreeSpace | S::LargePicture { .. } => {
                    return Err(Error::bare(Code::PayloadTooLarge));
                }
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                return Err(Error::bare(Code::BlobNotFound));
            }
            update = self
                .blobs
                .wait_attachment_status(&self.scope, update.revision)?;
        }
    }

    pub(crate) fn save_unique(
        &self,
        directory: &Path,
        title: &str,
        mime: Option<&str>,
    ) -> Result<crate::shared_download::Saved> {
        let name = safe_filename(title, mime);
        crate::shared_download::stage(&self.blobs, &self.scope, &directory.join(&name), self.read)?
            .publish_unique(directory, &name)
    }

    /// Download into the Store. The guarded stream is consumed without
    /// retaining the byte body or creating a second local file.
    pub(crate) fn download(&self) -> Result<()> {
        self.read
            .write(&self.blobs, &self.scope, &mut std::io::sink())?;
        Ok(())
    }

    pub(crate) fn prepare_open(
        &self,
        title: &str,
        mime: Option<&str>,
        internal: bool,
    ) -> Result<PreparedOpen> {
        if OpenType::from_mime(mime).is_none() {
            return Err(Error::bare(Code::UnsupportedMediaType));
        }
        let key = format!("shared-{}", uuid::Uuid::new_v4());
        let candidate =
            koru_window::temporary_open_path(&key, "attachment.bin", koru_window::OpenAs::AsIs);
        let directory = candidate.parent().ok_or_else(storage_failed)?;
        fs::create_dir_all(directory.parent().ok_or_else(storage_failed)?)
            .map_err(|_| storage_failed())?;
        fs::create_dir(directory).map_err(|_| storage_failed())?;
        let result = (|| {
            let staged =
                crate::shared_download::stage(&self.blobs, &self.scope, &candidate, self.read)?;
            let mut header = Vec::with_capacity(HEADER_BYTES);
            fs::File::open(staged.path())
                .map_err(|_| storage_failed())?
                .take(HEADER_BYTES as u64)
                .read_to_end(&mut header)
                .map_err(|_| storage_failed())?;
            let kind =
                open_type(mime, &header).ok_or_else(|| Error::bare(Code::UnsupportedMediaType))?;
            if internal && kind.is_picture() {
                let limit = koru_read::image_decode::INPUT_LIMIT as u64;
                if staged.size > limit {
                    return Err(Error::bare(Code::PayloadTooLarge));
                }
                let mut bytes = Vec::new();
                fs::File::open(staged.path())
                    .map_err(|_| storage_failed())?
                    .take(limit + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| storage_failed())?;
                let view = crate::image_decode::shared_viewer(&bytes)
                    .map_err(|_| Error::bare(Code::UnsupportedMediaType))?
                    .ok_or_else(|| Error::bare(Code::UnsupportedMediaType))?;
                return Ok(PreparedOpen::Picture(view));
            }
            let destination = directory.join(open_filename(title, kind));
            staged.publish(&destination, true)?;
            Ok(PreparedOpen::External(destination))
        })();
        if !matches!(result, Ok(PreparedOpen::External(_))) {
            let _ = fs::remove_dir(directory);
        }
        result
    }
}

pub(crate) fn open_external(path: &Path) -> Result<()> {
    let uri = path.to_str().ok_or_else(storage_failed)?;
    koru_window::open_uri(uri).map_err(|_| storage_failed())
}

fn storage_failed() -> Error {
    Error::bare(Code::StorageFailed)
}

#[cfg(test)]
mod tests;

/// Admission for decoded shared file viewers across all windows. A viewer
/// releases its share of the budget as soon as the last pixel owner closes.
pub(crate) struct ViewerBudget {
    retained: Vec<(std::sync::Weak<ViewerImage>, usize)>,
    byte_limit: usize,
}

impl Default for ViewerBudget {
    fn default() -> Self {
        Self {
            retained: Vec::new(),
            byte_limit: 384 * 1024 * 1024,
        }
    }
}

impl ViewerBudget {
    pub(crate) fn admit(&mut self, image: &std::sync::Arc<ViewerImage>) -> bool {
        const MAX_RETAINED: usize = 128;
        self.retained.retain(|(image, _)| image.strong_count() != 0);
        let used: usize = self.retained.iter().map(|(_, bytes)| *bytes).sum();
        let needed: usize = (0..image.levels())
            .map(|index| image.level(index).image.data.data().len())
            .sum();
        if self.retained.len() >= MAX_RETAINED || needed > self.byte_limit.saturating_sub(used) {
            return false;
        }
        self.retained
            .push((std::sync::Arc::downgrade(image), needed));
        true
    }
}
