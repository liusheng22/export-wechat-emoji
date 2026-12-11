#[cfg(any(target_os = "windows", test))]
use crate::wechat_db;
#[cfg(any(target_os = "windows", test))]
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
#[cfg(any(target_os = "windows", test))]
use sha2::{Digest, Sha256};
#[cfg(any(target_os = "windows", test))]
use std::io::{Read, Write};
#[cfg(any(target_os = "windows", test))]
use std::path::{Path, PathBuf};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowsAccount {
    wxid_dir: String,
    emoticon_db_path: String,
    mtime_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_wxid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
    is_current_likely_account: bool,
}

#[cfg(any(target_os = "windows", test))]
fn matches_profile_account(account_dir: &str, wxid: &str) -> bool {
    account_dir == wxid
        || account_dir
            .strip_prefix(wxid)
            .and_then(|suffix| suffix.strip_prefix('_'))
            .is_some_and(|suffix| suffix.len() == 4 && suffix.bytes().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(any(target_os = "windows", test))]
fn is_wechat_avatar_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|host| host == "qlogo.cn" || host.ends_with(".qlogo.cn"))
}

#[cfg(any(target_os = "windows", test))]
fn accounts_in(
    explicit: Option<&Path>,
    candidates: &[PathBuf],
) -> Result<Vec<WindowsAccount>, &'static str> {
    let defaults = candidates.iter().map(PathBuf::as_path);
    for root in explicit.into_iter().chain(defaults.filter(|_| explicit.is_none())) {
        let mut accounts = wechat_db::find_accounts(root).map_err(|_| "data_unreadable")?;
        if accounts.is_empty() {
            if explicit.is_some() && !root.is_dir() {
                return Err("data_unreadable");
            }
            continue;
        }
        let profile = crate::read_wechat_account_profile(root, false).ok().flatten();
        accounts.sort_by(|a, b| b.emoticon_db_mtime.cmp(&a.emoticon_db_mtime));
        return accounts
            .into_iter()
            .map(|account| {
                let path = account.emoticon_db.canonicalize().map_err(|_| "data_unreadable")?;
                let account_profile = profile.as_ref().filter(|profile| {
                    profile.wxid.as_deref().is_some_and(|wxid| matches_profile_account(&account.wxid, wxid))
                });
                Ok(WindowsAccount {
                    wxid_dir: account.wxid,
                    emoticon_db_path: path.to_string_lossy().into_owned(),
                    mtime_ms: account
                        .emoticon_db_mtime
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_millis()),
                    account_wxid: account_profile.and_then(|profile| profile.wxid.clone()),
                    display_name: account_profile.and_then(|profile| profile.display_name.clone()),
                    avatar_url: account_profile
                        .and_then(|profile| profile.avatar_url.as_ref())
                        .filter(|url| is_wechat_avatar_url(url))
                        .cloned(),
                    is_current_likely_account: account_profile.is_some(),
                })
            })
            .collect();
    }
    Ok(Vec::new())
}

#[cfg(any(target_os = "windows", test))]
fn key_path(cache: &Path, database: &Path) -> PathBuf {
    let identity = Sha256::digest(database.as_os_str().as_encoded_bytes());
    cache.join(format!("{identity:x}.key"))
}

#[cfg(any(target_os = "windows", test))]
fn clear_account_files(database: &Path, cache: &Path, output: &Path) -> Result<(), &'static str> {
    if !database.ends_with("db_storage/emoticon/emoticon.db") {
        return Err("data_unreadable");
    }
    let account = database.ancestors().nth(3)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .ok_or("data_unreadable")?;
    let canonical = database.canonicalize().unwrap_or_else(|_| database.to_owned());
    let paths = [
        key_path(cache, &canonical),
        output.join(format!("emoticon_dbkey_{account}.txt")),
        output.join(format!("emoticon_dbkey_{account}.log")),
        output.join(format!("emoticon_urls_{account}.txt")),
        output.join(format!("emoticon_urls_{account}.log")),
    ];
    let mut result = Ok(());
    for path in paths {
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                result = Err("cache_unavailable");
            }
        }
    }
    result
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn read_plain_favorites(database: &Path) -> Result<Option<Vec<String>>, &'static str> {
    let mut header = [0u8; 16];
    std::fs::File::open(database)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|_| "data_unreadable")?;
    if &header != b"SQLite format 3\0" {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "data_unreadable")?;
    wechat_db::collect_emoticon_urls(&conn, true).map(Some).map_err(|_| "data_unreadable")
}

#[cfg(any(target_os = "windows", test))]
fn read_favorites(
    database: &Path,
    cache: &Path,
    supplied_key: Option<&str>,
) -> Result<Vec<String>, &'static str> {
    let database = database.canonicalize().map_err(|_| "data_unreadable")?;
    if let Some(urls) = read_plain_favorites(&database)? {
        return Ok(urls);
    }
    let saved_key = key_path(cache, &database);
    let key = if let Some(key) = supplied_key {
        wechat_db::normalize_hex_key(key).ok_or("invalid_key")?
    } else {
        let cached = std::fs::read_to_string(&saved_key).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "key_required"
            } else {
                "cache_unavailable"
            }
        })?;
        wechat_db::normalize_hex_key(&cached).ok_or("invalid_key")?
    };

    let decrypted = wechat_db::decrypt_db_file_v4(&database, &key).map_err(|error| {
        if matches!(
            error.downcast_ref::<wechat_db::DecryptError>(),
            Some(wechat_db::DecryptError::HmacMismatch)
        ) {
            "invalid_key"
        } else {
            "data_unreadable"
        }
    })?;
    let temp = tempfile::tempdir().map_err(|_| "cache_unavailable")?;
    let snapshot = temp.path().join("emoticon.db");
    std::fs::write(&snapshot, decrypted).map_err(|_| "cache_unavailable")?;
    let conn = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "data_unreadable")?;
    let urls = wechat_db::collect_emoticon_urls(&conn, true).map_err(|_| "data_unreadable")?;

    if supplied_key.is_some() {
        std::fs::create_dir_all(cache).map_err(|_| "cache_unavailable")?;
        let mut temp = tempfile::NamedTempFile::new_in(cache).map_err(|_| "cache_unavailable")?;
        writeln!(temp, "{key}").map_err(|_| "cache_unavailable")?;
        temp.persist(saved_key).map_err(|_| "cache_unavailable")?;
    }
    Ok(urls)
}

#[cfg(any(target_os = "windows", test))]
fn read_favorites_from_key_file(
    database: &Path,
    cache: &Path,
    key_file: &Path,
) -> Result<Vec<String>, &'static str> {
    const MAX_KEY_FILE_BYTES: u64 = 256;
    let metadata = key_file.metadata().map_err(|_| "key_file_unreadable")?;
    if !metadata.is_file() {
        return Err("key_file_unreadable");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(key_file)
        .and_then(|file| file.take(MAX_KEY_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| "key_file_unreadable")?;
    if bytes.len() as u64 > MAX_KEY_FILE_BYTES {
        return Err("key_file_format");
    }
    let contents = std::str::from_utf8(&bytes).map_err(|_| "key_file_format")?;
    let key = wechat_db::normalize_hex_key(contents.trim_start_matches('\u{feff}'))
        .ok_or("key_file_format")?;
    read_favorites(database, cache, Some(&key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;
    use aes::{Aes128, Aes256};
    use cbc::cipher::{block_padding::NoPadding, BlockEncryptMut, KeyIvInit};
    use hmac::{Hmac, Mac};
    use pbkdf2::pbkdf2_hmac_array;
    use sha2::Sha512;

    const FAVORITE: &str = "https://example.invalid/favorite.gif";

    fn fixture_database(root: &Path, account: &str) -> PathBuf {
        let database = root.join(account).join("db_storage/emoticon/emoticon.db");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let conn = Connection::open(&database).unwrap();
        conn.pragma_update(None, "page_size", 4096).unwrap();
        let mut reserve = 80i32;
        // Reserve the same trailer space that SQLCipher uses in each page.
        let result = unsafe {
            rusqlite::ffi::sqlite3_file_control(
                conn.handle(),
                b"main\0".as_ptr().cast(),
                rusqlite::ffi::SQLITE_FCNTL_RESERVE_BYTES,
                (&mut reserve as *mut i32).cast(),
            )
        };
        assert_eq!(result, rusqlite::ffi::SQLITE_OK);
        conn.execute_batch(
            "CREATE TABLE kNonStoreEmoticonTable (
                md5 TEXT, thumb_url TEXT, tp_url TEXT, cdn_url TEXT, extern_url TEXT, encrypt_url TEXT
             );
             CREATE TABLE kFavEmoticonOrderTable (md5 TEXT);
             INSERT INTO kFavEmoticonOrderTable VALUES ('saved');",
        )
        .unwrap();
        for (md5, url) in [
            ("saved", FAVORITE),
            ("other", "https://example.invalid/other.gif"),
        ] {
            conn.execute("INSERT INTO kNonStoreEmoticonTable (md5, cdn_url) VALUES (?1, ?2)", [md5, url])
                .unwrap();
        }
        database
    }

    fn write_profile(root: &Path, wxid: &str, avatar_url: &str) {
        use aes::cipher::KeyInit;

        let mut payload = Vec::new();
        for (field, value) in [
            ("mmkv_key_user_name", wxid),
            ("mmkv_key_nick_name", "测试昵称"),
            ("mmkv_key_head_img_url", avatar_url),
        ] {
            payload.push(field.len() as u8);
            payload.extend_from_slice(field.as_bytes());
            payload.extend_from_slice(&[(value.len() + 1) as u8, value.len() as u8]);
            payload.extend_from_slice(value.as_bytes());
        }
        let mut key = [0; 16];
        key.copy_from_slice(&b"xwechat_crypt_key"[..16]);
        let cipher = Aes128::new_from_slice(&key).unwrap();
        let mut feedback = [0; 16].into();
        for chunk in payload.chunks_mut(16) {
            cipher.encrypt_block(&mut feedback);
            for (byte, keystream) in chunk.iter_mut().zip(feedback.iter()) {
                *byte ^= keystream;
            }
            if chunk.len() == 16 {
                feedback.copy_from_slice(chunk);
            }
        }
        let config = root.join("all_users/config/global_config");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let mut data = (payload.len() as u32).to_le_bytes().to_vec();
        data.extend_from_slice(&payload);
        std::fs::write(config, data).unwrap();
    }

    fn encrypt_fixture(database: &Path, key: &[u8; 32]) {
        let mut content = std::fs::read(database).unwrap();
        let salt = [0x45u8; 16];
        let mac_key = pbkdf2_hmac_array::<Sha512, 32>(key, &[0x45 ^ 0x3a; 16], 2);
        assert_eq!(content[20], 80);
        for (index, page) in content.chunks_exact_mut(4096).enumerate() {
            let start = if index == 0 { 16 } else { 0 };
            if index == 0 {
                page[..16].copy_from_slice(&salt);
            }
            let iv = [0x67; 16];
            cbc::Encryptor::<Aes256>::new_from_slices(key, &iv)
                .unwrap()
                .encrypt_padded_mut::<NoPadding>(&mut page[start..4016], 4016 - start)
                .unwrap();
            page[4016..4032].copy_from_slice(&iv);
            let mut mac = Hmac::<Sha512>::new_from_slice(&mac_key).unwrap();
            mac.update(&page[start..4032]);
            mac.update(&((index + 1) as u32).to_le_bytes());
            page[4032..].copy_from_slice(&mac.finalize().into_bytes());
        }
        std::fs::write(database, content).unwrap();
    }

    #[test]
    fn clears_only_the_selected_accounts_cache_and_reports_partial_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let out = dir.path().join("out");
        std::fs::create_dir(&cache).unwrap();
        std::fs::create_dir(&out).unwrap();
        let db = fixture_database(dir.path(), "wxid_a");
        let other = fixture_database(dir.path(), "wxid_ab");
        let key = key_path(&cache, &db.canonicalize().unwrap());
        let other_key = key_path(&cache, &other.canonicalize().unwrap());
        for path in [&key, &other_key] {
            std::fs::write(path, b"fixture").unwrap();
        }
        for name in ["emoticon_dbkey_wxid_a.txt", "emoticon_urls_wxid_a.txt",
                     "emoticon_urls_wxid_a.log", "emoticon_dbkey_wxid_ab.txt"] {
            std::fs::write(out.join(name), b"fixture").unwrap();
        }
        let blocked = out.join("emoticon_dbkey_wxid_a.log");
        std::fs::create_dir(&blocked).unwrap();
        assert_eq!(clear_account_files(&db, &cache, &out), Err("cache_unavailable"));
        assert!(!key.exists());
        assert!(!out.join("emoticon_dbkey_wxid_a.txt").exists());
        assert!(!out.join("emoticon_urls_wxid_a.txt").exists());
        assert!(!out.join("emoticon_urls_wxid_a.log").exists());
        std::fs::remove_dir(blocked).unwrap();
        assert_eq!(clear_account_files(&db, &cache, &out), Ok(()));
        assert!(other_key.exists());
        assert!(out.join("emoticon_dbkey_wxid_ab.txt").exists());
        assert!(db.is_file());
    }

    #[test]
    fn lists_accounts_in_unicode_directory_and_reads_only_favorites() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("微信数据").join("xwechat_files");
        let db = fixture_database(&root, "wxid_fixture");
        fixture_database(&root, "all_users");
        let accounts = accounts_in(None, &[dir.path().join("missing"), root.clone()]).unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].wxid_dir, "wxid_fixture");
        assert!(accounts[0].display_name.is_none());
        assert!(!accounts[0].is_current_likely_account);
        assert_eq!(accounts[0].emoticon_db_path, db.canonicalize().unwrap().to_string_lossy());
        assert_eq!(read_favorites(&db, dir.path(), None), Ok(vec![FAVORITE.to_string()]));
        let conn = Connection::open(&db).unwrap();
        conn.execute("DELETE FROM kFavEmoticonOrderTable", []).unwrap();
        assert_eq!(read_plain_favorites(&db), Ok(Some(Vec::new())));
        assert_eq!(read_favorites(&db, dir.path(), None), Ok(Vec::new()));
    }

    #[test]
    fn applies_the_local_profile_only_to_a_matching_account() {
        let root = tempfile::tempdir().unwrap();
        fixture_database(root.path(), "wxid_fixture_57c3");
        fixture_database(root.path(), "wxid_fixtureother_57c3");
        let avatar = "https://wx.qlogo.cn/mmhead/fixture/0";
        write_profile(root.path(), "wxid_fixture", avatar);

        let accounts = accounts_in(Some(root.path()), &[]).unwrap();
        let account = accounts.iter().find(|account| account.wxid_dir == "wxid_fixture_57c3").unwrap();
        assert!(account.is_current_likely_account);
        assert_eq!(account.account_wxid.as_deref(), Some("wxid_fixture"));
        assert_eq!(account.display_name.as_deref(), Some("测试昵称"));
        assert_eq!(account.avatar_url.as_deref(), Some(avatar));
        let other = accounts.iter().find(|account| account.wxid_dir == "wxid_fixtureother_57c3").unwrap();
        assert!(!other.is_current_likely_account);
        assert!(other.display_name.is_none());
        assert!(other.avatar_url.is_none());

        write_profile(root.path(), "wxid_fixture", "https://qlogo.cn.example.invalid/fixture");
        let accounts = accounts_in(Some(root.path()), &[]).unwrap();
        assert!(accounts.iter().all(|account| account.avatar_url.is_none()));

        write_profile(root.path(), "wxid_missing", avatar);
        let accounts = accounts_in(Some(root.path()), &[]).unwrap();
        assert!(accounts.iter().all(|account| account.display_name.is_none()));
    }

    #[test]
    fn caches_only_valid_keys_and_isolates_accounts_by_database_path() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("keys");
        let first = fixture_database(&dir.path().join("first"), "wxid_fixture");
        let second = fixture_database(&dir.path().join("second"), "wxid_fixture");
        let key = [0x23; 32];
        encrypt_fixture(&first, &key);
        encrypt_fixture(&second, &[0x24; 32]);

        assert_eq!(read_favorites(&first, &cache, None), Err("key_required"));
        assert_eq!(read_favorites(&first, &cache, Some(&"ff".repeat(32))), Err("invalid_key"));
        assert!(!cache.exists());
        let expected = Ok(vec![FAVORITE.to_string()]);
        assert_eq!(read_favorites(&first, &cache, Some(&hex::encode(key))), expected);
        assert_eq!(read_favorites(&first, &cache, None), expected);
        assert_eq!(read_favorites(&second, &cache, None), Err("key_required"));
        let cached = key_path(&cache, &first.canonicalize().unwrap());
        assert_eq!(std::fs::read_to_string(cached).unwrap().trim(), hex::encode(key));
    }

    #[test]
    fn imports_a_key_file_only_after_verification() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let database = fixture_database(dir.path(), "wxid_fixture");
        let key_file = dir.path().join("表情密钥.txt");
        let key = [0x25; 32];
        encrypt_fixture(&database, &key);

        assert_eq!(
            read_favorites_from_key_file(&database, &cache, &key_file),
            Err("key_file_unreadable")
        );
        for contents in [format!("{}\n{}", hex::encode(key), hex::encode(key)), " ".repeat(257)] {
            std::fs::write(&key_file, contents).unwrap();
            assert_eq!(
                read_favorites_from_key_file(&database, &cache, &key_file),
                Err("key_file_format")
            );
        }
        std::fs::write(&key_file, "ab".repeat(32)).unwrap();
        assert_eq!(
            read_favorites_from_key_file(&database, &cache, &key_file),
            Err("invalid_key")
        );
        assert!(!cache.exists());

        std::fs::write(&key_file, format!("\u{feff}0x{}\r\n", hex::encode(key))).unwrap();
        let expected = Ok(vec![FAVORITE.to_string()]);
        assert_eq!(read_favorites_from_key_file(&database, &cache, &key_file), expected);
        assert_eq!(read_favorites(&database, &cache, None), expected);
    }
}

#[cfg(target_os = "windows")]
fn cache_dir(app: &tauri::AppHandle) -> Result<PathBuf, &'static str> {
    app.path_resolver()
        .app_local_data_dir()
        .map(|path| path.join("windows-db-keys"))
        .ok_or("cache_unavailable")
}

#[cfg(target_os = "windows")]
pub(crate) fn cached_key_for(
    app: &tauri::AppHandle,
    database: &Path,
) -> Result<String, &'static str> {
    let path = database.canonicalize().unwrap_or_else(|_| database.to_path_buf());
    let key_file = key_path(&cache_dir(app)?, &path);
    let contents = std::fs::read_to_string(&key_file).map_err(|_| "key_required")?;
    wechat_db::normalize_hex_key(&contents).ok_or("invalid_key")
}

#[cfg(target_os = "windows")]
pub(crate) fn store_key_for(
    app: &tauri::AppHandle,
    database: &Path,
    key: &str,
) -> Result<(), &'static str> {
    let path = database.canonicalize().unwrap_or_else(|_| database.to_path_buf());
    let cache = cache_dir(app)?;
    std::fs::create_dir_all(&cache).map_err(|_| "cache_unavailable")?;
    let key_file = key_path(&cache, &path);
    let mut temp = tempfile::NamedTempFile::new_in(&cache).map_err(|_| "cache_unavailable")?;
    writeln!(temp, "{key}").map_err(|_| "cache_unavailable")?;
    temp.persist(&key_file).map_err(|_| "cache_unavailable")?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn list_windows_accounts(
    data_root: Option<String>,
) -> Result<Vec<WindowsAccount>, &'static str> {
    #[cfg(target_os = "windows")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let mut candidates = Vec::new();
            if let Some(home) = tauri::api::path::home_dir() {
                candidates.push(home.join("xwechat_files"));
                candidates.push(home.join("Documents").join("xwechat_files"));
            }
            if let Some(documents) = tauri::api::path::document_dir() {
                candidates.push(documents.join("xwechat_files"));
            }
            accounts_in(data_root.as_deref().map(Path::new), &candidates)
        })
        .await
        .map_err(|_| "data_unreadable")?
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = data_root;
        Err("unsupported_platform")
    }
}

#[tauri::command]
pub(crate) async fn read_windows_favorites(
    app: tauri::AppHandle,
    database: String,
    key: Option<String>,
    key_file: Option<String>,
) -> Result<Vec<String>, &'static str> {
    #[cfg(target_os = "windows")]
    {
        let cache = cache_dir(&app)?;
        tauri::async_runtime::spawn_blocking(move || {
            let database = Path::new(&database);
            match (key.as_deref(), key_file.as_deref()) {
                (None, Some(file)) => read_favorites_from_key_file(database, &cache, Path::new(file)),
                (Some(_), Some(_)) => Err("key_file_format"),
                (key, None) => read_favorites(database, &cache, key),
            }
        })
        .await
        .map_err(|_| "data_unreadable")?
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, database, key, key_file);
        Err("unsupported_platform")
    }
}

#[tauri::command]
pub(crate) fn clear_windows_key(
    app: tauri::AppHandle,
    database: String,
) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    {
        let output = app.path_resolver().app_data_dir().ok_or("cache_unavailable")?
            .join("export-wechat-emoji");
        clear_account_files(Path::new(&database), &cache_dir(&app)?, &output)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, database);
        Err("unsupported_platform")
    }
}

#[tauri::command]
pub(crate) fn open_windows_target(path: String) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::{c_void, OsStr};
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null;

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                window: *const c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show: i32,
            ) -> isize;
        }
        let directory = Path::new(&path);
        let target = if directory.is_absolute() && directory.is_dir() {
            path
        } else {
            let url = reqwest::Url::parse(&path).map_err(|_| "target_unavailable")?;
            if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
                return Err("target_unavailable");
            }
            url.to_string()
        };
        let mut wide: Vec<u16> = OsStr::new(&target).encode_wide().collect();
        if wide.contains(&0) {
            return Err("target_unavailable");
        }
        wide.push(0);
        // Use the registered handler without running a command interpreter.
        let result = unsafe { ShellExecuteW(null(), null(), wide.as_ptr(), null(), null(), 1) };
        if result <= 32 {
            return Err("target_unavailable");
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Err("unsupported_platform")
    }
}
