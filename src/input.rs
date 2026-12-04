//! Input expansion: `@path` references and image attachments.

use std::path::{Path, PathBuf};

use base64::Engine;

use crate::ai::types::Image;

const MAX_REFERENCED_FILE_BYTES: u64 = 100 * 1024;
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// A prompt with expanded `@path` text and any referenced images.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpandedInput {
    pub text: String,
    pub images: Vec<Image>,
}

/// Expands `@path` tokens into file (or directory) blocks appended to `text`
/// and collects referenced images separately. Missing and oversized paths are
/// left out; the original prompt stays unchanged.
pub fn expand(cwd: &Path, text: &str) -> ExpandedInput {
    let mut references = Vec::new();
    let mut images = Vec::new();
    for token in text.split_whitespace() {
        let Some(reference) = token.strip_prefix('@') else {
            continue;
        };
        if reference.is_empty() {
            continue;
        }
        let path = if Path::new(reference).is_absolute() {
            PathBuf::from(reference)
        } else {
            cwd.join(reference)
        };
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_file() {
            if let Some(mime_type) = image_mime(reference) {
                if metadata.len() <= MAX_IMAGE_BYTES
                    && let Ok(bytes) = std::fs::read(&path) {
                        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                        images.push(Image {
                            data,
                            mime_type: mime_type.to_string(),
                        });
                        references.push(format!("<image path=\"{reference}\" />"));
                    }
            } else if metadata.len() <= MAX_REFERENCED_FILE_BYTES
                && let Ok(content) = std::fs::read_to_string(&path) {
                    references.push(format!(
                        "<file path=\"{reference}\">\n{content}\n</file>"
                    ));
                }
        } else if metadata.is_dir()
            && let Ok(entries) = std::fs::read_dir(&path) {
                let mut names: Vec<String> = entries
                    .filter_map(Result::ok)
                    .map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                            format!("{name}/")
                        } else {
                            name
                        }
                    })
                    .collect();
                names.sort();
                references.push(format!(
                    "<directory path=\"{reference}\">\n{}\n</directory>",
                    names.join("\n")
                ));
            }
    }

    let text = if references.is_empty() {
        text.to_string()
    } else {
        format!("{text}\n\nReferenced files:\n{}", references.join("\n\n"))
    };
    ExpandedInput { text, images }
}

pub(crate) fn image_mime(path: &str) -> Option<&'static str> {
    let extension = path.rsplit('.').next()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_referenced_file_contents() {
        let dir = crate::test_support::temp_dir("input-expand");
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let expanded = expand(&dir, "look at @a.txt please");
        assert!(expanded.text.starts_with("look at @a.txt please"));
        assert!(expanded.text.contains("<file path=\"a.txt\">\nhello\n</file>"));
        assert!(expanded.images.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaves_missing_references_alone() {
        let dir = crate::test_support::temp_dir("input-missing");
        let expanded = expand(&dir, "no @missing.txt here");
        assert_eq!(expanded.text, "no @missing.txt here");
        assert!(expanded.images.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_directories() {
        let dir = crate::test_support::temp_dir("input-dir");
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("b.txt"), "").unwrap();
        let expanded = expand(&dir, "see @.");
        assert!(expanded.text.contains("<directory path=\".\">"));
        assert!(expanded.text.contains("b.txt"));
        assert!(expanded.text.contains("sub/"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_encodes_referenced_images() {
        let dir = crate::test_support::temp_dir("input-image");
        // 1x1 transparent PNG.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(dir.join("pixel.png"), png).unwrap();
        let expanded = expand(&dir, "look at @pixel.png");
        assert_eq!(expanded.images.len(), 1);
        assert_eq!(expanded.images[0].mime_type, "image/png");
        assert!(!expanded.images[0].data.is_empty());
        assert!(expanded.text.contains("<image path=\"pixel.png\" />"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
