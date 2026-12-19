use crate::sandbox::SandboxSession;
use crate::types::{ImageAttachment, ToolDefinition};
use base64::Engine as _;
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum image file size accepted by `view_image` (20 MiB).
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

pub fn view_image_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "view_image".to_string(),
        description: "Visually inspect a local image file (PNG, JPEG, GIF, or WEBP). \
                      Use this whenever you need to read screenshots, diagrams, plots, or images."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the image file (relative to cwd or absolute)."
                }
            },
            "required": ["path"]
        }),
    }
}

/// Sniff a supported image MIME type from leading magic bytes.
/// Never trusts file extensions so invalid or HTML error files cannot poison the conversation.
pub fn sniff_image_mime(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if data.len() >= 3 && &data[..3] == b"\xff\xd8\xff" {
        return Some("image/jpeg");
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

pub struct LoadedImage {
    pub attachment: ImageAttachment,
    pub bytes_len: usize,
    pub resolved_path: PathBuf,
}

/// Read, validate (sandbox + magic bytes + size), and base64-encode a local image file.
pub fn load_image_for_model(
    raw_path: &str,
    cwd: &Path,
    sandbox: Option<&SandboxSession>,
) -> Result<LoadedImage, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("missing required 'path' argument".to_string());
    }

    let candidate = Path::new(trimmed);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };

    if let Some(sb) = sandbox
        && !sb.is_path_readable(&resolved)
    {
        return Err(format!(
            "image path '{}' is outside the allowed sandbox read policy",
            trimmed
        ));
    }

    let meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("cannot access image '{}': {e}", trimmed))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular file", trimmed));
    }

    let file = std::fs::File::open(&resolved)
        .map_err(|e| format!("cannot open image '{}': {e}", trimmed))?;
    let mut data = Vec::with_capacity((meta.len() as usize).min(MAX_IMAGE_BYTES));
    file.take((MAX_IMAGE_BYTES as u64) + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("failed to read image '{}': {e}", trimmed))?;

    if data.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "image '{}' exceeds maximum size of {} bytes",
            trimmed, MAX_IMAGE_BYTES
        ));
    }

    let mime = sniff_image_mime(&data).ok_or_else(|| {
        format!(
            "'{}' is not a supported PNG, JPEG, GIF, or WEBP image",
            trimmed
        )
    })?;

    let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
    let data_url = format!("data:{mime};base64,{b64}");
    let bytes_len = data.len();

    Ok(LoadedImage {
        attachment: ImageAttachment {
            mime_type: mime.to_string(),
            data_url,
            path: Some(trimmed.to_string()),
        },
        bytes_len,
        resolved_path: resolved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_supported_image_formats() {
        assert_eq!(sniff_image_mime(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff_image_mime(b"\xff\xd8\xff\xe0rest"), Some("image/jpeg"));
        assert_eq!(sniff_image_mime(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff_image_mime(b"RIFF1234WEBP..."), Some("image/webp"));
        assert_eq!(sniff_image_mime(b"<html>not an image</html>"), None);
        assert_eq!(sniff_image_mime(b""), None);
    }

    #[test]
    fn load_valid_png_and_reject_fake_png() {
        let dir = std::env::temp_dir().join(format!("mu-img-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let png_path = dir.join("ok.png");
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        std::fs::write(&png_path, png_bytes).unwrap();

        let loaded = load_image_for_model("ok.png", &dir, None).expect("valid png");
        assert_eq!(loaded.attachment.mime_type, "image/png");
        assert!(loaded.attachment.data_url.starts_with("data:image/png;base64,"));
        assert_eq!(loaded.bytes_len, png_bytes.len());

        let fake_path = dir.join("fake.png");
        std::fs::write(&fake_path, b"<html>404</html>").unwrap();
        let err = load_image_for_model("fake.png", &dir, None)
            .err()
            .expect("should reject fake png");
        assert!(err.contains("not a supported PNG"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
