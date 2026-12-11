use aes::Aes256;
use anyhow::Context;
use cbc::cipher::block_padding::NoPadding;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac_array;
use rusqlite::Connection;
use sha2::Sha512;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tempfile::NamedTempFile;

#[derive(Debug, Clone)]
pub(crate) struct Account {
    pub(crate) wxid: String,
    pub(crate) emoticon_db: PathBuf,
    pub(crate) emoticon_db_mtime: Option<SystemTime>,
}

pub(crate) fn normalize_hex_key(input: &str) -> Option<String> {
    let k = input
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .trim();
    let k = k.to_ascii_lowercase();
    if k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(k)
}

pub(crate) fn find_accounts(base: &Path) -> anyhow::Result<Vec<Account>> {
    if !base.exists() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for ent in std::fs::read_dir(base).context("读取 xwechat_files 失败")? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().to_string();

        // 过滤掉微信内部已知的非账号共享目录
        let ignore_dirs = ["all_users", "Backup", "WMPF", "AppletCaches", "Update"];
        if ignore_dirs.contains(&name.as_str()) || name.starts_with('.') {
            continue;
        }

        let db = ent.path().join("db_storage/emoticon/emoticon.db");
        if db.exists() {
            let mtime = std::fs::metadata(&db).ok().and_then(|m| m.modified().ok());
            out.push(Account {
                wxid: name,
                emoticon_db: db,
                emoticon_db_mtime: mtime,
            });
        }
    }
    out.sort_by(|a, b| a.wxid.cmp(&b.wxid));
    Ok(out)
}

#[derive(Debug)]
pub(super) enum DecryptError {
    Io(std::io::Error),
    Invalid(String),
    HmacMismatch,
    Crypto(String),
}

impl From<std::io::Error> for DecryptError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl std::fmt::Display for DecryptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Invalid(e) => write!(f, "{e}"),
            Self::HmacMismatch => write!(f, "db key mismatch (HMAC verification failed)"),
            Self::Crypto(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DecryptError {}

/// 解密单页（4096 字节）的 SQLCipher 页面镜像。
/// `page_no` 从 1 开始；第 1 页开头 16 字节是 salt，明文里对应 "SQLite format 3\0"。
pub(super) fn decrypt_page_image(
    page: &[u8],
    page_no: u32,
    key: &[u8; 32],
    mac_key: &[u8; 32],
) -> Result<Vec<u8>, DecryptError> {
    const IV_SIZE: usize = 16;
    const HMAC_SHA512_SIZE: usize = 64;
    const AES_BLOCK_SIZE: usize = 16;
    const PAGE_SIZE: usize = 4096;
    const SALT_SIZE: usize = 16;

    if page.len() != PAGE_SIZE {
        return Err(DecryptError::Invalid("invalid page size".to_string()));
    }

    // SQLCipher reserved bytes per page are IV + HMAC, aligned to AES block size.
    let mut reserve = IV_SIZE + HMAC_SHA512_SIZE;
    if !reserve.is_multiple_of(AES_BLOCK_SIZE) {
        reserve = ((reserve / AES_BLOCK_SIZE) + 1) * AES_BLOCK_SIZE;
    }

    let offset = if page_no == 1 { SALT_SIZE } else { 0 };
    let iv_start = PAGE_SIZE - reserve;
    let iv_end = iv_start + IV_SIZE;
    let hmac_start = iv_end;
    let hmac_end = hmac_start + HMAC_SHA512_SIZE;

    let mut mac = Hmac::<Sha512>::new_from_slice(mac_key)
        .map_err(|e| DecryptError::Crypto(format!("hmac init: {e}")))?;
    mac.update(&page[offset..iv_end]);
    mac.update(&page_no.to_le_bytes());
    let expected = mac.finalize().into_bytes();
    if expected.as_slice() != &page[hmac_start..hmac_end] {
        return Err(DecryptError::HmacMismatch);
    }

    let mut scratch = page[offset..iv_start].to_vec();
    let decrypted_body = cbc::Decryptor::<Aes256>::new_from_slices(key, &page[iv_start..iv_end])
        .map_err(|e| DecryptError::Crypto(format!("cipher init: {e}")))?
        .decrypt_padded_mut::<NoPadding>(&mut scratch)
        .map_err(|e| DecryptError::Crypto(format!("decrypt failed: {e}")))?;

    let mut out = Vec::<u8>::with_capacity(PAGE_SIZE);
    if page_no == 1 {
        out.extend_from_slice(b"SQLite format 3");
        out.push(0x00);
    }
    out.extend_from_slice(decrypted_body);
    out.extend_from_slice(&page[iv_start..PAGE_SIZE]);
    Ok(out)
}

/// 解析 WAL 文件，返回（已提交帧：页号 -> WAL 内数据偏移，最终数据库页数）。
/// 只保留最后一次 commit 之前的帧；之后的未提交帧忽略。
/// SQLite WAL 校验和（walChecksum 算法）：按 32 位字对累加，字节序由文件 magic 决定。
pub(super) fn wal_checksum(data: &[u8], mut s0: u32, mut s1: u32, big_endian: bool) -> (u32, u32) {
    let read_u32 = |b: &[u8]| -> u32 {
        if big_endian {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    for pair in data.chunks_exact(8) {
        s0 = s0.wrapping_add(read_u32(&pair[0..4])).wrapping_add(s1);
        s1 = s1.wrapping_add(read_u32(&pair[4..8])).wrapping_add(s0);
    }
    (s0, s1)
}

/// 一次已提交事务：本事务写入的页（页号 + WAL 内数据偏移）与提交后的库页数。
pub(super) struct WalTransaction {
    pub(super) pages: Vec<(u32, usize)>,
    pub(super) db_size_after: u32,
}

/// 解析 WAL：校验头部与逐帧链式校验和，返回校验通过前缀内的已提交事务。
/// 校验和链断裂处之后的帧视为未提交并丢弃（与 SQLite 自身恢复语义一致：
/// 只重放有效前缀里的完整事务，不会出现"半个事务"被应用的情况）。
pub(super) fn collect_wal_transactions(wal: &[u8]) -> Option<Vec<WalTransaction>> {
    const WAL_HEADER_SIZE: usize = 32;
    const WAL_FRAME_HEADER_SIZE: usize = 24;
    const PAGE_SIZE: usize = 4096;

    if wal.len() < WAL_HEADER_SIZE {
        return None;
    }
    let magic = u32::from_be_bytes(wal[0..4].try_into().ok()?);
    let big_endian = match magic {
        0x377F_0682 => false,
        0x377F_0683 => true,
        _ => return None,
    };
    let page_size = u32::from_be_bytes(wal[8..12].try_into().ok()?) as usize;
    if page_size != PAGE_SIZE {
        return None;
    }
    // WAL 校验和值始终按大端存储；magic 只决定计算时输入字的字节序。
    let read_cksum = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    // 头部校验和覆盖前 24 字节，初值 (0, 0)。
    let stored_h0 = read_cksum(&wal[24..28]);
    let stored_h1 = read_cksum(&wal[28..32]);
    if wal_checksum(&wal[..24], 0, 0, big_endian) != (stored_h0, stored_h1) {
        return None;
    }
    let header_salt = &wal[16..24];

    let mut chain = (stored_h0, stored_h1);
    let mut transactions: Vec<WalTransaction> = Vec::new();
    let mut pending: Vec<(u32, usize)> = Vec::new();
    let mut offset = WAL_HEADER_SIZE;
    while offset + WAL_FRAME_HEADER_SIZE + PAGE_SIZE <= wal.len() {
        let page_no = u32::from_be_bytes(wal[offset..offset + 4].try_into().ok()?);
        let db_size_after = u32::from_be_bytes(wal[offset + 4..offset + 8].try_into().ok()?);
        let frame_salt = &wal[offset + 8..offset + 16];
        // salt 不匹配说明是 checkpoint 之后的旧帧，校验和链在此断裂。
        if frame_salt != header_salt || page_no == 0 {
            break;
        }
        // 帧校验和：帧头前 8 字节 + 页数据，链式承接上一帧（首帧承接头部）。
        let stored_c0 = read_cksum(&wal[offset + 16..offset + 20]);
        let stored_c1 = read_cksum(&wal[offset + 20..offset + 24]);
        let (mid0, mid1) = wal_checksum(
            &wal[offset..offset + 8],
            chain.0,
            chain.1,
            big_endian,
        );
        let checksum = wal_checksum(
            &wal[offset + WAL_FRAME_HEADER_SIZE..offset + WAL_FRAME_HEADER_SIZE + PAGE_SIZE],
            mid0,
            mid1,
            big_endian,
        );
        if checksum != (stored_c0, stored_c1) {
            break;
        }
        chain = (stored_c0, stored_c1);

        pending.push((page_no, offset + WAL_FRAME_HEADER_SIZE));
        if db_size_after != 0 {
            transactions.push(WalTransaction {
                pages: std::mem::take(&mut pending),
                db_size_after,
            });
        }
        offset += WAL_FRAME_HEADER_SIZE + PAGE_SIZE;
    }

    if transactions.is_empty() {
        return None;
    }
    Some(transactions)
}

pub(super) fn decrypt_db_file_v4_with_key(
    path: &Path,
    key_bytes: &[u8],
    treat_as_passphrase: bool,
) -> Result<Vec<u8>, DecryptError> {
    const KEY_SIZE: usize = 32;
    const ROUND_COUNT: u32 = 256_000;
    const PAGE_SIZE: usize = 4096;
    const SALT_SIZE: usize = 16;
    const SQLITE_HEADER: &[u8] = b"SQLite format 3";

    let buf = std::fs::read(path)?;
    if buf.starts_with(SQLITE_HEADER) {
        return Ok(buf);
    }
    if buf.len() < PAGE_SIZE || buf.len() % PAGE_SIZE != 0 {
        return Err(DecryptError::Invalid(
            "invalid encrypted db size".to_string(),
        ));
    }

    let salt = buf[..SALT_SIZE].to_vec();
    let mac_salt: Vec<u8> = salt.iter().map(|b| b ^ 0x3a).collect();

    if key_bytes.len() != KEY_SIZE {
        return Err(DecryptError::Invalid("db key must be 32 bytes".to_string()));
    }

    let key = if treat_as_passphrase {
        pbkdf2_hmac_array::<Sha512, KEY_SIZE>(key_bytes, &salt, ROUND_COUNT)
    } else {
        let mut k = [0u8; KEY_SIZE];
        k.copy_from_slice(key_bytes);
        k
    };
    let mac_key = pbkdf2_hmac_array::<Sha512, KEY_SIZE>(&key, &mac_salt, 2);

    let total_pages = buf.len() / PAGE_SIZE;
    let mut pages: Vec<Vec<u8>> = Vec::with_capacity(total_pages);
    for cur_page in 0..total_pages {
        let plain = decrypt_page_image(
            &buf[cur_page * PAGE_SIZE..(cur_page + 1) * PAGE_SIZE],
            (cur_page as u32) + 1,
            &key,
            &mac_key,
        )?;
        pages.push(plain);
    }

    // 微信运行时，最近的变更可能仍在 WAL 中；按事务合并，否则解密主库
    // 会漏掉新增/更新的表情记录。每个事务的所有页全部解密成功才应用，
    // 校验和通过却解密失败时明确报错——绝不返回新旧页面混合的数据库。
    // （校验和链断裂处之后的帧已在解析阶段按未提交丢弃，见 collect_wal_transactions。）
    let wal_path = {
        let mut s = path.as_os_str().to_os_string();
        s.push("-wal");
        PathBuf::from(s)
    };
    if let Ok(wal) = std::fs::read(&wal_path) {
        if let Some(transactions) = collect_wal_transactions(&wal) {
            for tx in &transactions {
                let target = tx.db_size_after as usize;
                if pages.len() < target {
                    pages.resize(target, vec![0u8; PAGE_SIZE]);
                }
                let mut decoded = Vec::with_capacity(tx.pages.len());
                for (page_no, data_offset) in &tx.pages {
                    let page_no = *page_no as usize;
                    if page_no == 0 || page_no > target {
                        return Err(DecryptError::Invalid(
                            "wal transaction references page out of range".to_string(),
                        ));
                    }
                    match decrypt_page_image(
                        &wal[*data_offset..*data_offset + PAGE_SIZE],
                        page_no as u32,
                        &key,
                        &mac_key,
                    ) {
                        Ok(plain) => decoded.push((page_no, plain)),
                        Err(_) => {
                            return Err(DecryptError::Invalid(
                                "wal frame failed page integrity check".to_string(),
                            ))
                        }
                    }
                }
                for (page_no, plain) in decoded {
                    pages[page_no - 1] = plain;
                }
                pages.truncate(target);
            }
        }
    }

    let mut decrypted = Vec::<u8>::with_capacity(pages.len() * PAGE_SIZE);
    for page in pages {
        decrypted.extend_from_slice(&page);
    }
    Ok(decrypted)
}

pub(crate) fn decrypt_db_file_v4(path: &Path, pkey_hex: &str) -> anyhow::Result<Vec<u8>> {
    let pass = hex::decode(pkey_hex).context("invalid db key hex")?;
    match decrypt_db_file_v4_with_key(path, &pass, true) {
        Ok(v) => Ok(v),
        Err(DecryptError::HmacMismatch) => {
            decrypt_db_file_v4_with_key(path, &pass, false).map_err(Into::into)
        }
        Err(e) => Err(e.into()),
    }
}

fn push_urls_from_string(value: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut start = 0usize;
    while start < value.len() {
        let remainder = &value[start..];
        let http_index = remainder.find("http://");
        let https_index = remainder.find("https://");
        let next = match (http_index, https_index) {
            (None, None) => break,
            (Some(i), None) => i,
            (None, Some(i)) => i,
            (Some(a), Some(b)) => a.min(b),
        };

        let absolute_start = start + next;
        let after_scheme = &value[absolute_start..];
        let end = after_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '\\'))
            .map(|i| absolute_start + i)
            .unwrap_or_else(|| value.len());

        if end > absolute_start {
            let url = value[absolute_start..end].to_string();
            if seen.insert(url.clone()) {
                out.push(url);
            }
        }

        start = end;
    }
}

fn normalize_extracted_url(url: &str) -> String {
    // Prefer https for stability.
    if let Some(rest) = url.strip_prefix("http://") {
        return format!("https://{rest}");
    }
    url.to_string()
}

fn score_emoticon_url(url: &str) -> i32 {
    // Heuristic scoring:
    // - Prefer wxapp/vweixinf `stodownload` links (most likely to be directly downloadable).
    // - Strongly de-prioritize mmbiz `mmemoticon` links (often anti-hotlink / placeholder).
    let u = url.to_ascii_lowercase();
    let mut score = 0i32;
    if u.starts_with("https://") {
        score += 20;
    }
    if u.contains("/stodownload") {
        score += 1000;
    }
    if u.contains("wxapp.tc.qq.com") {
        score += 500;
    } else if u.contains("vweixinf.tc.qq.com") {
        score += 400;
    }
    if u.contains("filekey=") {
        score += 100;
    }
    if u.contains("m=") {
        score += 50;
    }
    if u.contains("mmbiz.qpic.cn") {
        score -= 300;
    }
    if u.contains("/mmemoticon/") {
        score -= 100;
    }
    score
}

fn best_emoticon_url_from_fields(fields: &[Option<String>]) -> Option<String> {
    let mut candidates = Vec::<String>::new();
    let mut seen = HashSet::<String>::new();
    for s in fields.iter().flatten() {
        push_urls_from_string(s, &mut candidates, &mut seen);
    }
    if candidates.is_empty() {
        return None;
    }

    let mut best: Option<(i32, String)> = None;
    for c in candidates {
        let url = normalize_extracted_url(&c);
        let score = score_emoticon_url(&url);
        match &best {
            None => best = Some((score, url)),
            Some((best_score, best_url)) => {
                if score > *best_score || (score == *best_score && url.len() > best_url.len()) {
                    best = Some((score, url));
                }
            }
        }
    }
    best.map(|(_, u)| u)
}

pub(crate) fn extract_urls_from_emoticon_db(emoticon_db: &Path, db_key: &str) -> anyhow::Result<Vec<String>> {
    let decrypted = decrypt_db_file_v4(emoticon_db, db_key)?;

    let mut tmp = NamedTempFile::new().context("创建临时 db 失败")?;
    tmp.write_all(&decrypted).context("写入临时 db 失败")?;
    tmp.flush().ok();

    let conn = Connection::open(tmp.path()).context("打开临时 db 失败")?;
    collect_emoticon_urls(&conn, false)
}

pub(crate) fn collect_emoticon_urls(
    conn: &Connection,
    favorites_only: bool,
) -> anyhow::Result<Vec<String>> {
    let mut urls = Vec::<String>::new();
    let mut seen_md5 = HashSet::<String>::new();

    // Prefer order tables so we only export what the user has in their emoji panel.
    // Prefer "Fav" first to match the user's "收藏表情" expectation.
    let order_tables = ["kFavEmoticonOrderTable", "kCustomEmoticonOrderTable"];
    for table in order_tables {
        let sql = format!(
            "SELECT o.md5, n.thumb_url, n.tp_url, n.cdn_url, n.extern_url, n.encrypt_url \
             FROM {table} o LEFT JOIN kNonStoreEmoticonTable n ON o.md5 = n.md5 \
             ORDER BY o.rowid"
        );
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(e) if favorites_only => {
                let table_exists = conn
                    .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [table], |_| Ok(()));
                if !matches!(table_exists, Err(rusqlite::Error::QueryReturnedNoRows)) {
                    return Err(e.into());
                }
                continue;
            }
            Err(_) => continue,
        };
        let rows = match stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        }) {
            Ok(v) => v,
            Err(e) if favorites_only => return Err(e.into()),
            Err(_) => continue,
        };

        let before = urls.len();
        for row in rows {
            let (md5, thumb, tp, cdn, extern_url, encrypt_url) = match row {
                Ok(v) => v,
                Err(e) if favorites_only => return Err(e.into()),
                Err(_) => continue,
            };
            if md5.trim().is_empty() {
                continue;
            }
            if seen_md5.contains(&md5) {
                continue;
            }
            if let Some(best) =
                best_emoticon_url_from_fields(&[cdn, tp, thumb, extern_url, encrypt_url])
            {
                seen_md5.insert(md5);
                urls.push(best);
            }
        }

        // If we got anything from the preferred table, stop (avoid mixing "custom" into "fav").
        if favorites_only || urls.len() > before {
            break;
        }
    }

    // Fallback: scan the non-store table directly (one URL per md5).
    if urls.is_empty() && !favorites_only {
        let mut stmt = conn
            .prepare(
                "SELECT md5, thumb_url, tp_url, cdn_url, extern_url, encrypt_url FROM kNonStoreEmoticonTable",
            )
            .context("查询 kNonStoreEmoticonTable 失败")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .context("查询 kNonStoreEmoticonTable 失败")?;
        for row in rows {
            let (md5, thumb, tp, cdn, extern_url, encrypt_url) = row.context("读取行失败")?;
            if md5.trim().is_empty() {
                continue;
            }
            if !seen_md5.insert(md5) {
                continue;
            }
            if let Some(best) =
                best_emoticon_url_from_fields(&[cdn, tp, thumb, extern_url, encrypt_url])
            {
                urls.push(best);
            }
        }
    }

    Ok(urls)
}
