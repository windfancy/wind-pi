//! 字符集解码域。
//!
//! 纯计算：入参是插件已经拿到的字节，出参是文本。没有 IO、没有资源、
//! 没有 Scope 可校验的东西，所以这里直接实现 trait，不走 `dispatch()`
//! ——`dispatch()` 的意义是给一切有副作用的能力加能力闸门与审计，
//! 而解码没有副作用。顺带省掉 body 的 base64 往返。
//!
//! 编码表只存在宿主这一份：guest 侧不再链接 encoding_rs。

use encoding_rs::Encoding;

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::bindings::wt::windtoolkit::wt::text::{Decoded, Host};
use crate::wasm::state::HostState;

/// 头部嗅探窗口：与浏览器惯例一致，只看前 2KB。
const SNIFF_BYTES: usize = 2048;

impl Host for HostState {
    fn decode(&mut self, body: Vec<u8>, content_type: String) -> Result<Decoded, HostError> {
        let (text, encoding) = decode_text(&body, &content_type);
        Ok(Decoded { text, encoding })
    }
}

/// 声明优先，其次 meta 嗅探，最后 UTF-8。
///
/// 与旧 guest 实现保持同一判定顺序：Content-Type 里声明了非 UTF-8 的编码
/// 就直接用；声明 UTF-8 或没声明时才去看 `<meta charset>`，因为有些站点
/// 在头部写 utf-8、实际是 GBK。
pub fn decode_text(bytes: &[u8], content_type: &str) -> (String, String) {
    let declared =
        charset_label(content_type).and_then(|label| Encoding::for_label(label.as_bytes()));
    let encoding = match declared {
        Some(encoding) if encoding != encoding_rs::UTF_8 => encoding,
        _ => sniff_meta_encoding(bytes).unwrap_or(encoding_rs::UTF_8),
    };
    let (text, _, _) = encoding.decode(bytes);
    (text.into_owned(), encoding.name().to_string())
}

fn charset_label(content_type: &str) -> Option<String> {
    for token in content_type.split(';') {
        let token = token.trim();
        let Some(value) = token.strip_prefix("charset=").or_else(|| {
            // 头部大小写不固定，`Charset=` 也见过。
            let lowered = token.to_ascii_lowercase();
            lowered
                .starts_with("charset=")
                .then(|| &token["charset=".len()..])
        }) else {
            continue;
        };
        let value = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

fn sniff_meta_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(SNIFF_BYTES)]).to_ascii_lowercase();
    let pos = head.find("charset=")?;
    let tail = head[pos + "charset=".len()..].trim_start_matches(['"', '\'', ' ']);
    let label: String = tail
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .collect();
    if label.is_empty() {
        return None;
    }
    Encoding::for_label(label.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_charset_wins() {
        let body = "中文".as_bytes();
        let gbk = encoding_rs::GBK.encode("中文").0.into_owned();
        let (text, encoding) = decode_text(&gbk, "text/html; charset=gbk");
        assert_eq!(text, "中文");
        assert_eq!(encoding, "GBK");
        assert_ne!(body, gbk.as_slice());
    }

    #[test]
    fn meta_sniff_overrides_utf8_declaration() {
        let mut body = b"<html><head><meta charset=\"gbk\"></head><body>".to_vec();
        body.extend_from_slice(&encoding_rs::GBK.encode("漏洞").0);
        let (text, encoding) = decode_text(&body, "text/html; charset=utf-8");
        assert_eq!(encoding, "GBK");
        assert!(text.contains("漏洞"), "{text}");
    }

    #[test]
    fn no_declaration_falls_back_to_utf8() {
        let (text, encoding) = decode_text("测试".as_bytes(), "");
        assert_eq!(text, "测试");
        assert_eq!(encoding, "UTF-8");
    }

    #[test]
    fn quoted_and_uppercase_charset_tokens_are_accepted() {
        assert_eq!(
            charset_label("text/html; Charset=\"GB2312\"").as_deref(),
            Some("GB2312")
        );
        assert_eq!(charset_label("text/html"), None);
    }

    #[test]
    fn invalid_bytes_never_fail() {
        let (text, encoding) = decode_text(&[0xff, 0xfe, 0x00], "text/plain");
        assert_eq!(encoding, "UTF-8");
        assert!(!text.is_empty());
    }
}
