//! Task XML files, as taskschd.msc reads and writes them.
//!
//! taskschd.msc exports UTF-16 LE with a byte-order mark and an
//! `encoding="UTF-16"` declaration; schtasks and hand-written files are often
//! UTF-8. We read either and always write the taskschd.msc form, so our
//! exports import back into the stock tool (and `schtasks /create /xml`).

use std::path::Path;

use windows::Win32::System::TaskScheduler::ITaskService;

use crate::definition::{self, TaskSpec};
use crate::tasks::split_path;

const DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-16"?>"#;

/// Text of a task XML file, without its `<?xml ...?>` declaration: the text
/// reaches Task Scheduler as a UTF-16 string, so a declaration naming another
/// encoding would only contradict it.
pub fn decode(bytes: &[u8]) -> Result<String, String> {
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes)?,
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes)?,
        [0xEF, 0xBB, 0xBF, rest @ ..] => utf8(rest)?,
        // No byte-order mark: an XML file starts with '<' (or whitespace),
        // so a zero byte in the first pair gives UTF-16 away.
        [a, 0, ..] if *a != 0 => utf16(bytes, u16::from_le_bytes)?,
        [0, b, ..] if *b != 0 => utf16(bytes, u16::from_be_bytes)?,
        _ => utf8(bytes)?,
    };
    Ok(strip_declaration(&text).to_string())
}

fn utf8(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec())
        .map_err(|_| "The file is not UTF-8 or UTF-16 text.".to_string())
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err("The file ends in the middle of a UTF-16 character.".into());
    }
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| unit(*c)).collect();
    String::from_utf16(&units).map_err(|_| "The file is not valid UTF-16 text.".to_string())
}

fn strip_declaration(text: &str) -> &str {
    let t = text.trim_start();
    if t.starts_with("<?xml")
        && let Some(end) = t.find("?>")
    {
        return t[end + 2..].trim_start();
    }
    t
}

/// The bytes of an exported file: UTF-16 LE with a byte-order mark and a
/// UTF-16 declaration, like taskschd.msc writes.
pub fn encode(xml: &str) -> Vec<u8> {
    let body = strip_declaration(xml);
    let text = format!("{DECLARATION}\r\n{body}");
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFF, 0xFE]);
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Writes the registered task at `task_path` to `file`.
pub fn export(svc: &ITaskService, task_path: &str, file: &Path) -> Result<(), String> {
    let (folder, name) = split_path(task_path);
    // SAFETY: COM calls on a connected ITaskService; the BSTR arguments are
    // owned temporaries and the returned interfaces and BSTR are owned.
    let xml = unsafe {
        svc.GetFolder(&windows::core::BSTR::from(folder))
            .and_then(|f| f.GetTask(&windows::core::BSTR::from(name)))
            .and_then(|t| t.Xml())
    }
    .map_err(|e| e.message().to_string())?;
    std::fs::write(file, encode(&xml.display().to_string())).map_err(|e| e.to_string())
}

/// Reads `file` into a new-task spec for `folder`, named after the file.
pub fn import(svc: &ITaskService, folder: &str, file: &Path) -> Result<TaskSpec, String> {
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let xml = decode(&bytes)?;
    let name = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    definition::import(svc, folder, &name, &xml)
        .map_err(|e| format!("The file is not a valid task definition.\n{}", e.message()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASK: &str =
        "<Task xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\"><Actions/></Task>";

    fn utf16le(s: &str, bom: bool) -> Vec<u8> {
        let mut v = if bom { vec![0xFF, 0xFE] } else { vec![] };
        for u in s.encode_utf16() {
            v.extend_from_slice(&u.to_le_bytes());
        }
        v
    }

    #[test]
    fn reads_every_encoding() {
        let decl16 = format!("{DECLARATION}\r\n{TASK}");
        let decl8 = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{TASK}");
        let mut be = vec![0xFE, 0xFF];
        for u in decl16.encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let mut bom8 = vec![0xEF, 0xBB, 0xBF];
        bom8.extend_from_slice(decl8.as_bytes());
        for bytes in [
            utf16le(&decl16, true),
            utf16le(&decl16, false),
            be,
            bom8,
            decl8.clone().into_bytes(),
            TASK.as_bytes().to_vec(),
        ] {
            assert_eq!(decode(&bytes).as_deref(), Ok(TASK));
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode(&[0xC3, 0x28]).is_err());
        assert!(decode(&[0xFF, 0xFE, 0x3C]).is_err());
    }

    #[test]
    fn round_trip() {
        let bytes = encode(&format!("<?xml version=\"1.0\"?>{TASK}"));
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        assert_eq!(bytes, utf16le(&format!("{DECLARATION}\r\n{TASK}"), true));
        assert_eq!(decode(&bytes).as_deref(), Ok(TASK));
    }

    #[test]
    fn keeps_non_ascii() {
        let xml = "<Task><Description>Ütemező – 日本</Description></Task>";
        assert_eq!(decode(&encode(xml)).as_deref(), Ok(xml));
    }
}
