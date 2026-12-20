//! Browser extensions: WebView2 loads every unpacked extension found in
//! the Extensions folder (wry iterates its subfolders at startup), and the
//! profile tells us the id each one got, which the popup needs.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::mpsc;
#[cfg(windows)]
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauri::Webview;
#[cfg(windows)]
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_13, ICoreWebView2BrowserExtensionList, ICoreWebView2Profile7,
};
#[cfg(windows)]
use webview2_com::ProfileGetBrowserExtensionsCompletedHandler;
#[cfg(windows)]
use windows_core::Interface;

#[cfg(windows)]
use crate::com;

#[derive(Clone, Debug, serde::Serialize)]
pub struct InstalledExtension {
    pub id: String,
    pub name: String,
}

/// One extension folder, matched to the id WebView2 gave it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ExtensionEntry {
    pub folder: String,
    /// Absolute path, for the "Folder" button.
    pub path: String,
    pub name: String,
    pub id: Option<String>,
    pub popup: Option<String>,
}

/// Lists the extensions WebView2 loaded for this profile.
#[cfg(windows)]
pub fn installed(webview: &Webview) -> Result<Vec<InstalledExtension>, String> {
    let (tx, rx) = mpsc::channel();
    webview
        .with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                return;
            };
            let Ok(profile) = core
                .cast::<ICoreWebView2_13>()
                .and_then(|core| core.Profile())
                .and_then(|profile| profile.cast::<ICoreWebView2Profile7>())
            else {
                return;
            };
            let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
                move |hr, list: Option<ICoreWebView2BrowserExtensionList>| {
                    let mut found = Vec::new();
                    if hr.is_ok()
                        && let Some(list) = list
                    {
                        let mut count = 0;
                        if list.Count(&mut count).is_ok() {
                            for index in 0..count {
                                if let Ok(extension) = list.GetValueAtIndex(index) {
                                    found.push(InstalledExtension {
                                        id: com::get(|p| extension.Id(p)),
                                        name: com::get(|p| extension.Name(p)),
                                    });
                                }
                            }
                        }
                    }
                    let _ = tx.send(found);
                    Ok(())
                },
            ));
            let _ = profile.GetBrowserExtensions(&handler);
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "listing extensions timed out".to_string())
}

/// Other platforms do not load Chrome extensions through the engine.
#[cfg(not(windows))]
pub fn installed(_webview: &Webview) -> Result<Vec<InstalledExtension>, String> {
    Ok(Vec::new())
}

/// The popup page an extension declares in its manifest.
pub fn popup_page(folder: &Path) -> Option<String> {
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?).ok()?;
    manifest
        .pointer("/action/default_popup")
        .or_else(|| manifest.pointer("/browser_action/default_popup"))
        .and_then(|page| page.as_str())
        .map(str::to_string)
}

/// The extension's display name, as WebView2 knows it.
pub fn manifest_name(folder: &Path) -> Option<String> {
    let raw = manifest_raw_name(folder)?;
    // Chrome extensions may localize their name: "__MSG_extName__".
    if let Some(key) = raw
        .strip_prefix("__MSG_")
        .and_then(|rest| rest.strip_suffix("__"))
    {
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?)
                .ok()?;
        let locale = manifest
            .get("default_locale")
            .and_then(|locale| locale.as_str())
            .unwrap_or("en");
        let messages: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(folder.join("_locales").join(locale).join("messages.json"))
                .ok()?,
        )
        .ok()?;
        return messages
            .get(key)
            .and_then(|message| message.get("message"))
            .and_then(|message| message.as_str())
            .map(str::to_string);
    }
    Some(raw)
}

/// The name exactly as the manifest spells it, localization placeholders included.
pub fn manifest_raw_name(folder: &Path) -> Option<String> {
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("manifest.json")).ok()?).ok()?;
    manifest
        .get("name")
        .and_then(|name| name.as_str())
        .map(str::to_string)
}

/// Every unpacked extension folder under `root`. Dot folders are install
/// staging areas, not extensions.
pub fn folders(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join("manifest.json").is_file())
                .filter(|path| {
                    !path
                        .file_name()
                        .map(|name| name.to_string_lossy().starts_with('.'))
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// Deletes one extension folder. `folder` must be a single folder name, so a
/// caller can never escape `root`.
pub fn remove(root: &Path, folder: &str) -> Result<(), String> {
    let mut components = Path::new(folder).components();
    let single = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if !single {
        return Err("not an extension folder name".into());
    }
    let path = root.join(folder);
    if !path.is_dir() {
        return Err(format!("no extension folder named {folder}"));
    }
    std::fs::remove_dir_all(&path).map_err(|e| e.to_string())
}

/// The Chrome-version string sent to Google's update endpoint. Any recent
/// Chrome version works; this one only asks for a CRX3 build.
const CHROME_PRODVERSION: &str = "140.0.0.0";

/// The 32-letter extension id, from a Web Store URL, a chrome-extension://
/// URL or the bare id.
pub fn parse_id(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    let candidate = if let Some(rest) = trimmed.strip_prefix("chrome-extension://") {
        rest.split('/').next().unwrap_or("")
    } else if trimmed.contains('/') {
        trimmed
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
    } else {
        trimmed
    };
    let candidate = candidate.split(['?', '#']).next().unwrap_or("");
    if candidate.len() == 32 && candidate.bytes().all(|b| (b'a'..=b'p').contains(&b)) {
        Ok(candidate.to_string())
    } else {
        Err("expected a Chrome Web Store URL or a 32-letter extension id".into())
    }
}

/// Google's official CRX endpoint for an extension id.
fn crx_url(id: &str) -> String {
    format!(
        "https://clients2.google.com/service/update2/crx?response=redirect\
         &prodversion={CHROME_PRODVERSION}&acceptformat=crx2,crx3&x=id%3D{id}%26uc"
    )
}

/// The Chrome id encoded in 16 bytes (each hex nibble becomes a-p).
fn id_from_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .map(|nibble| (b'a' + nibble) as char)
        .collect()
}

/// The id of a public key: the first 16 bytes of its SHA-256.
fn id_from_key(key: &[u8]) -> String {
    id_from_bytes(&Sha256::digest(key)[..16])
}

/// A protobuf varint and the bytes after it.
fn read_varint(data: &[u8]) -> Result<(u64, &[u8]), String> {
    let mut value = 0u64;
    for (index, byte) in data.iter().enumerate() {
        if index >= 10 {
            return Err("malformed protobuf varint".into());
        }
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, &data[index + 1..]));
        }
    }
    Err("truncated protobuf varint".into())
}

/// The length-delimited fields of a protobuf message: (field number, value).
fn proto_fields(mut data: &[u8]) -> Result<Vec<(u64, &[u8])>, String> {
    let mut fields = Vec::new();
    while !data.is_empty() {
        let (key, rest) = read_varint(data)?;
        let (field, wire) = (key >> 3, key & 7);
        data = match wire {
            0 => read_varint(rest)?.1,
            1 => rest.get(8..).ok_or("truncated protobuf field")?,
            2 => {
                let (len, rest) = read_varint(rest)?;
                let len = usize::try_from(len).map_err(|_| "protobuf length overflow")?;
                let value = rest.get(..len).ok_or("truncated protobuf field")?;
                fields.push((field, value));
                &rest[len..]
            }
            5 => rest.get(4..).ok_or("truncated protobuf field")?,
            _ => return Err("unsupported protobuf wire type".into()),
        };
    }
    Ok(fields)
}

/// Checks a CRX3 header against the requested id: the signed header's
/// `crx_id` and a public key must both belong to that extension.
/// The signatures themselves are not verified.
fn verify_crx3_header(header: &[u8], expected: &str) -> Result<(), String> {
    let mut declared: Option<&[u8]> = None;
    let mut keys: Vec<&[u8]> = Vec::new();
    for (field, value) in proto_fields(header)? {
        match field {
            // sha256_with_rsa / sha256_with_ecdsa: repeated AsymmetricKeyProof
            2 | 3 => {
                for (nested, proof) in proto_fields(value)? {
                    if nested == 1 {
                        keys.push(proof);
                    }
                }
            }
            // signed_header_data: SignedData { crx_id }
            10000 => {
                for (nested, signed) in proto_fields(value)? {
                    if nested == 1 {
                        declared = Some(signed);
                    }
                }
            }
            _ => {}
        }
    }
    let declared = declared.ok_or("the CRX header carries no crx_id to check")?;
    if declared.len() != 16 {
        return Err("the CRX header's crx_id is not 16 bytes".into());
    }
    let declared = id_from_bytes(declared);
    if declared != expected {
        return Err(format!("the CRX is for {declared}, not {expected}"));
    }
    if keys.is_empty() {
        return Err("the CRX header carries no public key".into());
    }
    if !keys.iter().any(|key| id_from_key(key) == expected) {
        return Err(format!("the CRX public key does not belong to {expected}"));
    }
    Ok(())
}

/// Strips the CRX header and checks that it describes `expected`. Only the
/// header's id and public key are checked, not its signatures.
fn crx_payload(bytes: &[u8], expected: &str) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"Cr24" {
        return Err("not a CRX file (missing the Cr24 magic)".into());
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes"));
    let start = match version {
        // CRX2: magic, version, public key length, signature length, key, signature.
        2 => {
            let key_len = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
            let sig_len = u32::from_le_bytes(
                bytes
                    .get(12..16)
                    .ok_or("truncated CRX2 header")?
                    .try_into()
                    .expect("4 bytes"),
            ) as usize;
            let key = bytes
                .get(16..16 + key_len)
                .ok_or("truncated CRX2 public key")?;
            let derived = id_from_key(key);
            if derived != expected {
                return Err(format!("the CRX is for {derived}, not {expected}"));
            }
            16 + key_len + sig_len
        }
        // CRX3: magic, version, header length, protobuf header.
        3 => {
            let header_len = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
            let header = bytes
                .get(12..12 + header_len)
                .ok_or("truncated CRX3 header")?;
            verify_crx3_header(header, expected)?;
            12 + header_len
        }
        other => return Err(format!("unsupported CRX version {other}")),
    };
    let payload = bytes.get(start..).ok_or("truncated CRX payload")?;
    if !payload.starts_with(b"PK\x03\x04") {
        return Err("the CRX payload is not a zip archive".into());
    }
    Ok(payload.to_vec())
}

/// Unpacks the zip payload into `staging`, refusing entries that escape it and
/// capping the total uncompressed size.
fn unpack(payload: &[u8], staging: &Path) -> Result<(), String> {
    const LIMIT: u64 = 512 * 1024 * 1024;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(payload))
        .map_err(|e| format!("the CRX payload is not a valid zip: {e}"))?;
    let mut budget = LIMIT;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index_with_options(
                index,
                zip::read::ZipReadOptions::new().enforce_header_consistency(true),
            )
            .map_err(|e| format!("reading the CRX zip failed: {e}"))?;
        let relative = file.enclosed_name().ok_or_else(|| {
            format!(
                "the CRX contains an unsafe path: {}",
                file.name()
                    .map(|name| name.into_owned())
                    .unwrap_or_default()
            )
        })?;
        let out = staging.join(relative);
        if file.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if file.size() > budget {
            return Err(format!(
                "the extension is larger than {} MB",
                LIMIT / 1024 / 1024
            ));
        }
        budget -= file.size();
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut writer = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut file, &mut writer).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Downloads and installs a Chrome Web Store extension under `root`, as
/// `<root>\<id>`, and returns the id. The CRX header is checked against the
/// id; its signatures are not verified.
pub fn install(root: &Path, input: &str) -> Result<String, String> {
    let id = parse_id(input)?;
    let bytes = http_get(&crx_url(&id))?;
    let payload = crx_payload(&bytes, &id)?;

    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let staging = root.join(format!(".install-{id}"));
    let target = root.join(&id);
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
    }
    let unpacked = (|| -> Result<(), String> {
        unpack(&payload, &staging)?;
        if !staging.join("manifest.json").is_file() {
            return Err("the CRX has no manifest.json".into());
        }
        Ok(())
    })();
    if let Err(error) = unpacked {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }

    if target.exists() {
        let backup = root.join(format!(".old-{id}"));
        let _ = std::fs::remove_dir_all(&backup);
        std::fs::rename(&target, &backup).map_err(|e| e.to_string())?;
        if let Err(error) = std::fs::rename(&staging, &target) {
            let _ = std::fs::rename(&backup, &target);
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error.to_string());
        }
        let _ = std::fs::remove_dir_all(&backup);
    } else {
        std::fs::rename(&staging, &target).map_err(|e| e.to_string())?;
    }
    Ok(id)
}

/// Downloads a URL over WinHTTP (the system proxy and TLS stack).
#[cfg(windows)]
fn http_get(url: &str) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR};

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }

    let parsed = tauri::Url::parse(url).map_err(|e| e.to_string())?;
    let host = parsed.host_str().ok_or("the URL has no host")?;
    let secure = parsed.scheme() == "https";
    let port = parsed
        .port_or_known_default()
        .ok_or("the URL has no port")?;
    let mut target = parsed.path().to_string();
    if let Some(query) = parsed.query() {
        target.push('?');
        target.push_str(query);
    }

    unsafe {
        let session = Handle(WinHttpOpen(
            &HSTRING::from("Pell/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(host), port, 0));
        if connect.0.is_null() {
            return Err("WinHttpConnect failed".into());
        }
        let flags = if secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            &HSTRING::from("GET"),
            &HSTRING::from(target),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_le_bytes()),
        );

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("sending the request failed: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("receiving the response failed: {e}"))?;

        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("reading the status code failed: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("the download answered HTTP {status}"));
        }

        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|e| format!("reading the download failed: {e}"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(body)
    }
}

#[cfg(not(windows))]
fn http_get(_url: &str) -> Result<Vec<u8>, String> {
    Err("extension downloads are only implemented on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_from_urls_and_bare_ids() {
        let id = "a".repeat(32);
        assert_eq!(parse_id(&id).unwrap(), id);
        assert_eq!(
            parse_id(&format!(
                "https://chromewebstore.google.com/detail/slug/{id}?hl=en"
            ))
            .unwrap(),
            id
        );
        assert_eq!(
            parse_id(&format!("chrome-extension://{id}/popup.html")).unwrap(),
            id
        );
        assert!(parse_id("https://example.com/").is_err());
        assert!(parse_id("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());
    }

    #[test]
    fn installed_folders_skip_staging_directories() {
        let root = std::env::temp_dir().join(format!("extensions-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::write(root.join("real/manifest.json"), "{}").unwrap();
        std::fs::create_dir_all(root.join(".install-abc")).unwrap();
        std::fs::write(root.join(".install-abc/manifest.json"), "{}").unwrap();
        let found = folders(&root);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("real"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_only_takes_a_folder_name() {
        let root = std::env::temp_dir().join(format!("extensions-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real")).unwrap();
        assert!(remove(&root, "..").is_err());
        assert!(remove(&root, "real/../real").is_err());
        assert!(remove(&root, "missing").is_err());
        remove(&root, "real").unwrap();
        assert!(!root.join("real").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Real network: downloads Bitwarden from the Chrome Web Store, checks
    /// the CRX header and unpacks it. Run with
    /// `cargo test --lib -- --ignored installs_a_real_extension`.
    #[test]
    #[ignore = "downloads from the Chrome Web Store"]
    fn installs_a_real_extension() {
        let root = std::env::temp_dir().join(format!("extensions-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let id = install(
            &root,
            "https://chromewebstore.google.com/detail/bitwarden-password-manager/\
             nngceckbapebfimnlniiiahkandclblb",
        )
        .unwrap();
        assert_eq!(id, "nngceckbapebfimnlniiiahkandclblb");
        assert!(root.join(&id).join("manifest.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_chrome_id_encoding_is_a_to_p() {
        assert_eq!(id_from_bytes(&[0x00, 0x1f, 0xff]), "aabppp");
    }
}
