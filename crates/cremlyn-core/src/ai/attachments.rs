//! Bounded, provider-neutral attachments prepared before the user authorizes upload.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use rustix::fs::OFlags;

use super::protected_paths::{FileAccess, authorize_agent_path, is_blocked_secret_path};
use super::redact_secrets;
use crate::error::CremlynError;

pub const MAX_ATTACHMENTS: usize = 5;
pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_ATTACHMENT_TEXT_BYTES: usize = 64 * 1024;
const MAX_IMAGE_PIXELS: u64 = 32_000_000;
const MAX_IMAGE_SIDE: u32 = 16_384;

#[derive(Debug, Clone, Copy)]
pub struct AttachmentCapabilities {
    pub images: bool,
}

impl AttachmentCapabilities {
    pub const TEXT_ONLY: Self = Self { images: false };
    pub const TEXT_AND_IMAGES: Self = Self { images: true };
}

/// The default permits explicit, user-selected files outside a workspace.
#[derive(Debug, Default)]
pub struct AttachmentPolicy {
    roots: Option<Vec<PathBuf>>,
}

impl AttachmentPolicy {
    /// Restrict reads to existing, canonical workspace roots.
    pub fn restricted_to(roots: &[PathBuf]) -> Result<Self, CremlynError> {
        let roots = roots
            .iter()
            .map(|root| authorize_agent_path(root, FileAccess::Read))
            .collect::<Result<Vec<_>, _>>()?;
        if roots.iter().any(|root| !root.is_dir()) {
            return Err(attachment_error("attachment roots must be directories"));
        }
        Ok(Self { roots: Some(roots) })
    }
}

/// Prepared payload. The bytes are intentionally excluded from Debug and serialization.
#[derive(Clone)]
pub enum AttachmentPart {
    Text(Arc<str>),
    Png(Arc<[u8]>),
    Jpeg(Arc<[u8]>),
}

impl AttachmentPart {
    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Text(_) => "text/plain",
            Self::Png(_) => "image/png",
            Self::Jpeg(_) => "image/jpeg",
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Png(bytes) | Self::Jpeg(bytes) => bytes.len(),
        }
    }
}

#[derive(Clone)]
pub struct AttachmentPreview {
    name: String,
    original_size: usize,
    image_dimensions: Option<(u32, u32)>,
    redactions: usize,
    part: AttachmentPart,
}

impl AttachmentPreview {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn original_size(&self) -> usize {
        self.original_size
    }

    pub fn payload_size(&self) -> usize {
        self.part.len()
    }

    pub fn image_dimensions(&self) -> Option<(u32, u32)> {
        self.image_dimensions
    }

    pub fn redactions(&self) -> usize {
        self.redactions
    }

    pub fn part(&self) -> &AttachmentPart {
        &self.part
    }
}

pub const THUMBNAIL_WIDTH: usize = 40;
pub const THUMBNAIL_HEIGHT: usize = 18;

/// Decode only the prepared PNG or JPEG bytes with bounded ImageMagick resources.
pub fn attachment_thumbnail(attachment: &AttachmentPreview) -> Result<Vec<[u8; 3]>, CremlynError> {
    let (format, bytes) = match attachment.part() {
        AttachmentPart::Png(bytes) => ("png:-", bytes.as_ref()),
        AttachmentPart::Jpeg(bytes) => ("jpeg:-", bytes.as_ref()),
        AttachmentPart::Text(_) => return Err(attachment_error("attachment is not an image")),
    };
    let mut child = Command::new("/usr/bin/timeout")
        .env_clear()
        .args([
            "-k",
            "1",
            "3",
            "/usr/bin/magick",
            "-limit",
            "thread",
            "1",
            "-limit",
            "memory",
            "128MiB",
            "-limit",
            "map",
            "0",
            "-limit",
            "disk",
            "0",
            format,
            "-thumbnail",
            "40x18",
            "-background",
            "#171717",
            "-alpha",
            "remove",
            "-gravity",
            "center",
            "-extent",
            "40x18",
            "-depth",
            "8",
            "rgb:-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| attachment_error("image preview requires ImageMagick and timeout"))?;
    let input = child
        .stdin
        .take()
        .ok_or_else(|| attachment_error("image preview input is unavailable"));
    let sent = input.and_then(|mut input| input.write_all(bytes).map_err(Into::into));
    let mut data = Vec::new();
    let expected = THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT * 3;
    let received = child
        .stdout
        .take()
        .ok_or_else(|| attachment_error("image preview output is unavailable"))
        .and_then(|output| {
            output
                .take(expected as u64 + 1)
                .read_to_end(&mut data)
                .map_err(Into::into)
        });
    if sent.is_err() || received.is_err() || data.len() > expected {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if !status.success() || data.len() != expected {
        return Err(attachment_error(
            "could not preview this image; check that ImageMagick is installed",
        ));
    }
    sent?;
    received?;
    Ok(data.as_chunks::<3>().0.to_vec())
}

pub fn thumbnail_text(pixels: &[[u8; 3]]) -> String {
    const DENSITY: &[u8] = b" .:-=+*#%@";
    pixels
        .chunks(THUMBNAIL_WIDTH)
        .map(|row| {
            row.iter()
                .map(|[r, g, b]| {
                    let luminance =
                        (u16::from(*r) * 54 + u16::from(*g) * 183 + u16::from(*b) * 19) / 256;
                    char::from(DENSITY[usize::from(luminance) * (DENSITY.len() - 1) / 255])
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Per-turn queue. Dropping or clearing it discards the prepared payloads.
#[derive(Default)]
pub struct AttachmentQueue {
    items: Vec<AttachmentPreview>,
}

impl AttachmentQueue {
    pub fn items(&self) -> &[AttachmentPreview] {
        &self.items
    }

    pub fn push(&mut self, preview: AttachmentPreview) -> Result<(), CremlynError> {
        let total: usize = self
            .items
            .iter()
            .map(AttachmentPreview::original_size)
            .sum();
        let payload_total: usize = self.items.iter().map(AttachmentPreview::payload_size).sum();
        let text_total: usize = self.items.iter().map(text_bytes).sum();
        if self.items.len() == MAX_ATTACHMENTS
            || total + preview.original_size() > MAX_ATTACHMENT_BYTES
            || payload_total + preview.payload_size() > MAX_ATTACHMENT_BYTES
            || text_total + text_bytes(&preview) > MAX_ATTACHMENT_TEXT_BYTES
        {
            return Err(attachment_error("per-turn attachment limit exceeded"));
        }
        self.items.push(preview);
        Ok(())
    }

    pub fn remove(&mut self, index: usize) -> Option<AttachmentPreview> {
        (index < self.items.len()).then(|| self.items.remove(index))
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

fn text_bytes(preview: &AttachmentPreview) -> usize {
    match preview.part() {
        AttachmentPart::Text(text) => text.len(),
        AttachmentPart::Png(_) | AttachmentPart::Jpeg(_) => 0,
    }
}

/// Prepare an explicitly selected regular file without contacting a provider.
pub fn prepare_attachment(
    path: &Path,
    policy: &AttachmentPolicy,
    capabilities: AttachmentCapabilities,
) -> Result<AttachmentPreview, CremlynError> {
    let name = path
        .file_name()
        .ok_or_else(|| attachment_error("attachment requires a file name"))?
        .to_string_lossy();
    let resolved = authorize_agent_path(path, FileAccess::Read)?;
    if policy
        .roots
        .as_ref()
        .is_some_and(|roots| !roots.iter().any(|root| resolved.starts_with(root)))
    {
        return Err(attachment_error(
            "attachment path is outside the authorized workspace",
        ));
    }
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(&resolved)?;
    let opened = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if opened != resolved || is_blocked_secret_path(&opened) {
        return Err(attachment_error("attachment path is protected"));
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(attachment_error(
            "attachment must be a regular file of at most 10 MiB",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_ATTACHMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    prepare_input(&name, &bytes, capabilities, false)
}

/// Prepare PNG or JPEG bytes from an explicitly selected clipboard image.
pub fn prepare_clipboard_image(
    bytes: &[u8],
    capabilities: AttachmentCapabilities,
) -> Result<AttachmentPreview, CremlynError> {
    prepare_input("Clipboard image", bytes, capabilities, true)
}

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SIGNATURE: &[u8; 2] = b"\xff\xd8";

fn attachment_error(message: &str) -> CremlynError {
    CremlynError::Ai(message.into())
}

fn prepare_input(
    name: &str,
    bytes: &[u8],
    capabilities: AttachmentCapabilities,
    image_only: bool,
) -> Result<AttachmentPreview, CremlynError> {
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(attachment_error("attachment exceeds 10 MiB"));
    }
    let image = bytes.starts_with(PNG_SIGNATURE) || bytes.starts_with(JPEG_SIGNATURE);
    let name = redact_secrets(&name.replace(char::is_control, " "));
    let mut redactions = name.redactions;
    let (part, image_dimensions) = if image {
        if !capabilities.images {
            return Err(attachment_error(
                "selected provider does not accept image attachments",
            ));
        }
        let sanitized = if bytes.starts_with(PNG_SIGNATURE) {
            sanitize_png(bytes)?
        } else {
            sanitize_jpeg(bytes)?
        };
        let part = if bytes.starts_with(PNG_SIGNATURE) {
            AttachmentPart::Png(sanitized.bytes.into())
        } else {
            AttachmentPart::Jpeg(sanitized.bytes.into())
        };
        (part, Some(sanitized.dimensions))
    } else {
        let unsupported =
            || attachment_error("supported attachments are UTF-8 text, PNG, and JPEG");
        if image_only {
            return Err(unsupported());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| unsupported())?;
        if text.len() > MAX_ATTACHMENT_TEXT_BYTES {
            return Err(attachment_error("text attachment exceeds 64 KiB"));
        }
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t'))
        {
            return Err(unsupported());
        }
        let sanitized = redact_secrets(text);
        if sanitized.text.len() > MAX_ATTACHMENT_TEXT_BYTES {
            return Err(attachment_error("redacted text attachment exceeds 64 KiB"));
        }
        redactions += sanitized.redactions;
        (AttachmentPart::Text(sanitized.text.into()), None)
    };
    Ok(AttachmentPreview {
        name: name.text,
        original_size: bytes.len(),
        image_dimensions,
        redactions,
        part,
    })
}

struct SanitizedImage {
    bytes: Vec<u8>,
    dimensions: (u32, u32),
}

fn bounded_dimensions(width: u32, height: u32) -> bool {
    (1..=MAX_IMAGE_SIDE).contains(&width)
        && (1..=MAX_IMAGE_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

fn be_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn be_u16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

const PNG_CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ if value & 1 == 1 { 0xedb8_8320 } else { 0 };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

fn png_crc(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc = (crc >> 8) ^ PNG_CRC_TABLE[((crc & 0xff) as u8 ^ byte) as usize];
    }
    !crc
}

// Validate the PNG container and retain only static image data and transparency.
fn sanitize_png(bytes: &[u8]) -> Result<SanitizedImage, CremlynError> {
    let malformed = || attachment_error("invalid or unsupported PNG attachment");
    let mut remaining = &bytes[PNG_SIGNATURE.len()..];
    let mut output = Vec::from(PNG_SIGNATURE.as_slice());
    let mut dimensions = None;
    let mut palette_entries = 0;
    let mut transparency = false;
    let mut idat_bytes = 0;
    let mut seen_idat = false;
    let mut after_idat = false;
    let mut color = 0;
    let mut depth = 0;
    while let Some(header) = remaining.get(..8) {
        let length = be_u32(header) as usize;
        let chunk = remaining.get(..12 + length).ok_or_else(malformed)?;
        let kind = &header[4..];
        let data = &chunk[8..8 + length];
        remaining = &remaining[chunk.len()..];
        if !kind.iter().all(u8::is_ascii_alphabetic)
            || !kind[2].is_ascii_uppercase()
            || png_crc(&chunk[4..8 + length]) != be_u32(&chunk[8 + length..])
            || (dimensions.is_none() && kind != b"IHDR")
        {
            return Err(malformed());
        }

        let keep = match kind {
            b"IHDR" if dimensions.is_none() && length == 13 => {
                let width = be_u32(data);
                let height = be_u32(&data[4..]);
                depth = data[8];
                color = data[9];
                let valid_factors = matches!(
                    (color, depth),
                    (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) | (2 | 4 | 6, 8 | 16)
                );
                if !bounded_dimensions(width, height)
                    || !valid_factors
                    || data[10] != 0
                    || data[11] != 0
                    || data[12] > 1
                {
                    return Err(malformed());
                }
                dimensions = Some((width, height));
                true
            }
            b"PLTE"
                if !seen_idat
                    && !after_idat
                    && !transparency
                    && palette_entries == 0
                    && !matches!(color, 0 | 4)
                    && (3..=768).contains(&length)
                    && length.is_multiple_of(3) =>
            {
                palette_entries = length / 3;
                if color == 3 && palette_entries > 1 << depth {
                    return Err(malformed());
                }
                true
            }
            b"tRNS" if !seen_idat && !after_idat && !transparency => {
                let valid = match color {
                    0 => length == 2,
                    2 => length == 6,
                    3 => (1..=palette_entries).contains(&length),
                    _ => false,
                };
                if !valid {
                    return Err(malformed());
                }
                transparency = true;
                true
            }
            b"IDAT" if !after_idat && (color != 3 || palette_entries > 0) => {
                seen_idat = true;
                idat_bytes += length;
                true
            }
            b"IEND" if idat_bytes > 0 && length == 0 && remaining.is_empty() => {
                output.extend_from_slice(chunk);
                return Ok(SanitizedImage {
                    bytes: output,
                    dimensions: dimensions.ok_or_else(malformed)?,
                });
            }
            b"tRNS" | b"acTL" | b"fcTL" | b"fdAT" => return Err(malformed()),
            _ if kind[0].is_ascii_uppercase() => return Err(malformed()),
            _ => false,
        };
        if kind != b"IDAT" && seen_idat {
            after_idat = true;
        }
        if keep {
            output.extend_from_slice(chunk);
        }
    }
    Err(malformed())
}

// Validate the marker stream for common Huffman-coded JPEG frames. APP and COM
// segments are omitted, including embedded thumbnails, EXIF, ICC, and comments.
fn sanitize_jpeg(bytes: &[u8]) -> Result<SanitizedImage, CremlynError> {
    let malformed = || attachment_error("invalid or unsupported JPEG attachment");
    let mut output = Vec::from(JPEG_SIGNATURE.as_slice());
    let mut remaining = &bytes[JPEG_SIGNATURE.len()..];
    let mut dimensions = None;
    let mut seen_scan = false;
    let mut quantization = false;
    let mut huffman = false;
    while remaining.first() == Some(&0xff) {
        let prefix = remaining.iter().take_while(|&&byte| byte == 0xff).count();
        let marker = *remaining.get(prefix).ok_or_else(malformed)?;
        let mut payload = &remaining[prefix + 1..];
        if marker == 0xd9 && seen_scan && payload.is_empty() {
            output.extend_from_slice(&[0xff, marker]);
            return Ok(SanitizedImage {
                bytes: output,
                dimensions: dimensions.ok_or_else(malformed)?,
            });
        }
        let length = usize::from(be_u16(payload.get(..2).ok_or_else(malformed)?));
        if length < 2 {
            return Err(malformed());
        }
        let segment = payload.get(..length).ok_or_else(malformed)?;
        let data = &segment[2..];
        payload = &payload[length..];
        match marker {
            0xe0..=0xef | 0xfe => {}
            0xc0..=0xc2 if dimensions.is_none() && data.len() >= 6 => {
                let height = u32::from(be_u16(&data[1..]));
                let width = u32::from(be_u16(&data[3..]));
                let components = usize::from(data[5]);
                if !bounded_dimensions(width, height)
                    || !matches!(components, 1 | 3)
                    || data.len() != 6 + 3 * components
                    || data[0] != 8
                {
                    return Err(malformed());
                }
                dimensions = Some((width, height));
            }
            0xdb if !data.is_empty() => quantization = true,
            0xc4 if !data.is_empty() => huffman = true,
            0xdd if data.len() == 2 => {}
            0xda if dimensions.is_some() && quantization && huffman && !data.is_empty() => {
                let components = usize::from(data[0]);
                if !(1..=3).contains(&components) || data.len() != 4 + 2 * components {
                    return Err(malformed());
                }
                seen_scan = true;
            }
            _ => return Err(malformed()),
        }
        if !matches!(marker, 0xe0..=0xef | 0xfe) {
            output.extend_from_slice(&[0xff, marker]);
            output.extend_from_slice(segment);
        }
        if marker == 0xda {
            let length = jpeg_scan_len(payload).ok_or_else(malformed)?;
            output.extend_from_slice(&payload[..length]);
            payload = &payload[length..];
        }
        remaining = payload;
    }
    Err(malformed())
}

fn jpeg_scan_len(bytes: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != 0xff {
            index += 1;
            continue;
        }
        let marker_start = index;
        while bytes.get(index) == Some(&0xff) {
            index += 1;
        }
        match bytes.get(index)? {
            0 | 0xd0..=0xd7 => index += 1,
            _ if marker_start > 0 => return Some(marker_start),
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {

    #[test]
    #[ignore = "requires the optional ImageMagick binary"]
    fn renders_a_prepared_image_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAQAAAAEAQMAAACTPww9AAAAA1BMVEX/AAAZ4gk3AAAAC0lEQVQI12NggAAAAAgAAS8g3TEAAAAASUVORK5CYII=")?;
        let image = prepare_clipboard_image(&bytes, AttachmentCapabilities::TEXT_AND_IMAGES)?;
        let preview = attachment_thumbnail(&image)?;
        assert_eq!(preview.len(), THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT);
        let middle = preview[(THUMBNAIL_HEIGHT / 2) * THUMBNAIL_WIDTH + THUMBNAIL_WIDTH / 2];
        assert!(
            middle[0] > 220 && middle[1] < 30 && middle[2] < 30,
            "{middle:?}"
        );
        Ok(())
    }

    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        output.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let offset = output.len();
        output.extend_from_slice(kind);
        output.extend_from_slice(data);
        output.extend_from_slice(&png_crc(&output[offset..]).to_be_bytes());
    }

    fn png() -> Vec<u8> {
        let mut bytes = Vec::from(PNG_SIGNATURE.as_slice());
        png_chunk(
            &mut bytes,
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0],
        );
        png_chunk(&mut bytes, b"tEXt", b"Comment\0private metadata");
        png_chunk(
            &mut bytes,
            b"IDAT",
            &[8, 215, 99, 248, 255, 255, 63, 0, 5, 254, 2, 254],
        );
        png_chunk(&mut bytes, b"IEND", &[]);
        bytes
    }

    #[test]
    fn validates_png_bytes_and_strips_metadata_regardless_of_filename() -> Result<(), CremlynError>
    {
        assert_eq!(png_crc(b"IEND"), 0xae42_6082);
        let bytes = png();
        let preview = prepare_input(
            "screenshot.txt",
            &bytes,
            AttachmentCapabilities::TEXT_AND_IMAGES,
            false,
        )?;
        assert_eq!(preview.name(), "screenshot.txt");
        assert_eq!(preview.image_dimensions(), Some((1, 1)));
        assert_eq!(preview.part().mime_type(), "image/png");
        assert!(preview.payload_size() < preview.original_size());
        assert!(prepare_clipboard_image(&bytes, AttachmentCapabilities::TEXT_ONLY).is_err());
        let AttachmentPart::Png(clean) = preview.part() else {
            panic!("expected PNG")
        };
        assert!(!clean.windows(4).any(|part| part == b"tEXt"));
        assert!(sanitize_png(clean).is_ok());
        let mut corrupt = bytes;
        corrupt[29] ^= 1;
        assert!(
            prepare_clipboard_image(&corrupt, AttachmentCapabilities::TEXT_AND_IMAGES).is_err()
        );
        corrupt = png();
        corrupt.push(0);
        assert!(
            prepare_clipboard_image(&corrupt, AttachmentCapabilities::TEXT_AND_IMAGES).is_err()
        );
        Ok(())
    }

    #[test]
    fn strips_jpeg_metadata_and_rejects_truncation() -> Result<(), CremlynError> {
        // A one-pixel grayscale JPEG with a JFIF APP0 segment.
        let jpeg: &[u8] = &[
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x10, 0x0b, 0x0c,
            0x0e, 0x0c, 0x0a, 0x10, 0x0e, 0x0d, 0x0e, 0x12, 0x11, 0x10, 0x13, 0x18, 0x28, 0x1a,
            0x18, 0x16, 0x16, 0x18, 0x31, 0x23, 0x25, 0x1d, 0x28, 0x3a, 0x33, 0x3d, 0x3c, 0x39,
            0x33, 0x38, 0x37, 0x40, 0x48, 0x5c, 0x4e, 0x40, 0x44, 0x57, 0x45, 0x37, 0x38, 0x50,
            0x6d, 0x51, 0x57, 0x5f, 0x62, 0x67, 0x68, 0x67, 0x3e, 0x4d, 0x71, 0x79, 0x70, 0x64,
            0x78, 0x5c, 0x65, 0x67, 0x63, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01, 0x00, 0x01,
            0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0xff, 0xc4,
            0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00,
            0x3f, 0x00, 0x40, 0x7f, 0xff, 0xd9,
        ];
        let preview = prepare_clipboard_image(jpeg, AttachmentCapabilities::TEXT_AND_IMAGES)?;
        assert_eq!(preview.part().mime_type(), "image/jpeg");
        assert_eq!(preview.image_dimensions(), Some((1, 1)));
        assert_eq!(preview.payload_size(), preview.original_size() - 18);
        assert!(
            prepare_clipboard_image(
                &jpeg[..jpeg.len() - 1],
                AttachmentCapabilities::TEXT_AND_IMAGES
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn blocks_sensitive_paths_and_enforces_queue_limits() -> Result<(), CremlynError> {
        let temp = std::env::temp_dir().join(format!(
            "cremlyn-attachment-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| attachment_error("invalid clock"))?
                .as_nanos()
        ));
        fs::create_dir(&temp)?;
        let protected = temp.join(".env");
        let misleading = temp.join("screen.md");
        fs::write(&protected, b"API_KEY=secret")?;
        fs::write(&misleading, png())?;
        let policy = AttachmentPolicy::restricted_to(std::slice::from_ref(&temp))?;
        let preview = prepare_attachment(
            &misleading,
            &policy,
            AttachmentCapabilities::TEXT_AND_IMAGES,
        )?;
        let blocked = prepare_attachment(&protected, &policy, AttachmentCapabilities::TEXT_ONLY);
        fs::remove_dir_all(&temp)?;
        assert!(blocked.is_err());
        let mut queue = AttachmentQueue::default();
        queue.push(preview)?;
        assert!(queue.remove(1).is_none());
        assert!(queue.remove(0).is_some());
        let bytes = vec![b'x'; MAX_ATTACHMENT_TEXT_BYTES / 2 + 1];
        queue.push(prepare_input(
            "x",
            &bytes,
            AttachmentCapabilities::TEXT_ONLY,
            false,
        )?)?;
        assert!(
            queue
                .push(prepare_input(
                    "y",
                    &bytes,
                    AttachmentCapabilities::TEXT_ONLY,
                    false
                )?)
                .is_err()
        );
        assert!(
            prepare_input(
                "x",
                &vec![0; MAX_ATTACHMENT_BYTES + 1],
                AttachmentCapabilities::TEXT_ONLY,
                false
            )
            .is_err()
        );
        queue.clear();
        assert!(queue.items().is_empty());
        Ok(())
    }
}
