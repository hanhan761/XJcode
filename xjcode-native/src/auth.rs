use aes::cipher::{AsyncStreamCipher, BlockDecryptMut, KeyIvInit};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::Zeroize;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub access_key: String,
    pub secret: String,
    pub account_id: String,
}
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials([REDACTED])")
    }
}
impl Drop for Credentials {
    fn drop(&mut self) {
        self.access_key.zeroize();
        self.secret.zeroize();
    }
}
pub const WEB_SESSION: &str = "$xjcode-web-session$";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSession { pub iam_cookie: String, pub aigw_cookie: String, pub csrf: String }
impl Drop for WebSession { fn drop(&mut self) { self.iam_cookie.zeroize(); self.aigw_cookie.zeroize(); self.csrf.zeroize(); } }
impl Credentials {
    pub fn web_session(&self) -> Result<Option<WebSession>> {
        if self.access_key != WEB_SESSION { return Ok(None); }
        let session: WebSession = serde_json::from_str(&self.secret).context("校园会话格式无效")?;
        ensure!(!session.iam_cookie.is_empty() && !session.aigw_cookie.is_empty() && session.iam_cookie.len() + session.aigw_cookie.len() <= 12000 && session.csrf.len() <= 2048, "校园会话格式无效");
        reqwest::header::HeaderValue::from_str(&session.iam_cookie).context("校园会话格式无效")?;
        reqwest::header::HeaderValue::from_str(&session.aigw_cookie).context("校园会话格式无效")?;
        reqwest::header::HeaderValue::from_str(&session.csrf).context("校园会话格式无效")?;
        Ok(Some(session))
    }
    pub fn validate(&self) -> Result<()> {
        if self.access_key == WEB_SESSION {
            ensure!(!self.account_id.is_empty() && self.account_id.len() <= 512, "登录返回的账号信息无效");
            self.web_session()?;
            return Ok(());
        }
        ensure!(
            (8..=256).contains(&self.access_key.len())
                && (8..=256).contains(&self.secret.len())
                && !self.account_id.is_empty()
                && self.account_id.len() <= 512,
            "登录返回的凭据格式无效"
        );
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LoginResult {
    pub nonce: String,
    pub account_id: String,
    pub tenant_id: String,
    pub access_key: String,
    pub encrypted_secret: String,
}
pub fn decode_secret(secret: &str, tenant: &str) -> Result<String> {
    let bytes = if let Some(code) = secret.strip_prefix("$aes-cfb$") {
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(code)
            .context("密钥编码无效")?;
        ensure!(bytes.len() > 16, "加密密钥过短");
        let key = Sha256::digest(tenant.as_bytes());
        let iv = bytes[..16].to_vec();
        cfb_mode::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv)
            .map_err(|_| anyhow::anyhow!("密钥解密失败"))?
            .decrypt(&mut bytes[16..]);
        bytes[16..].to_vec()
    } else if let Some(code) = secret.strip_prefix("$aes-cbc$") {
        let bytes = hex::decode(code).context("密钥编码无效")?;
        ensure!(tenant.is_ascii(), "租户标识格式不支持");
        let mut key = [b'0'; 16];
        let n = tenant.len().min(16);
        key[..n].copy_from_slice(&tenant.as_bytes()[..n]);
        cbc::Decryptor::<aes::Aes128>::new(&key.into(), &key.into())
            .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(&bytes)
            .map_err(|_| anyhow::anyhow!("密钥解密失败"))?
    } else {
        ensure!(
            !secret.starts_with('$'),
            "平台密钥加密格式已变化，请更新 XJCode"
        );
        secret.as_bytes().to_vec()
    };
    String::from_utf8(bytes).context("解密后的密钥不是有效文本")
}
#[cfg(windows)]
pub const CREDENTIALS_FILE: &str = "credentials.dpapi";
#[cfg(not(windows))]
pub const CREDENTIALS_FILE: &str = "credentials.json";

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn home() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("XJCODE_HOME") {
        let p = PathBuf::from(p);
        ensure!(p.is_absolute(), "XJCODE_HOME 必须是绝对路径");
        return Ok(p);
    }
    Ok(user_home_dir()
        .context("找不到用户主目录，请设置 XJCODE_HOME")?
        .join(".xjcode"))
}
pub fn mark_home(home: &Path) -> Result<()> {
    ensure!(home.is_absolute(),"XJCODE_HOME 必须是绝对路径");
    let profile = user_home_dir();
    ensure!(home.parent().is_some() && profile.as_deref()!=Some(home) && !home.components().any(|c|c.as_os_str()==".codex"),"请使用独立的 XJCode 数据目录");
    let may_own=!home.exists() || std::fs::read_dir(home)?.next().is_none() || home.file_name().is_some_and(|n|n==".xjcode");
    if may_own {atomic_write(&home.join(".xjcode-data-owner"),b"XJCode data v1")?;}
    Ok(())
}
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("无效保存路径")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!("无法原子保存 XJCode 文件"))?;
    Ok(())
}
pub fn atomic_write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("无效保存路径")?;
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .context("无法设置 XJCode 凭据目录权限为 0700")?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!("无法原子保存 XJCode 凭据文件"))?;
    Ok(())
}
pub fn save_at(home: &Path, c: &Credentials) -> Result<()> {
    mark_home(home)?;
    c.validate()?;
    let mut plain = serde_json::to_vec(c)?;
    let protected = protect(&plain);
    plain.zeroize();
    let mut protected = protected?;
    let res = atomic_write_secret(&home.join(CREDENTIALS_FILE), &protected);
    protected.zeroize();
    res
}
pub fn load_at(home: &Path) -> Result<Credentials> {
    let mut raw =
        std::fs::read(home.join(CREDENTIALS_FILE)).context("尚未登录，请运行 xjcode login")?;
    if raw.len() > 16384 {
        raw.zeroize();
        anyhow::bail!("凭据文件大小异常");
    }
    let plain = unprotect(&raw);
    raw.zeroize();
    let mut plain = plain?;
    let parsed = serde_json::from_slice::<Credentials>(&plain);
    plain.zeroize();
    let c = parsed.context("凭据文件损坏，请重新登录")?;
    c.validate()?;
    Ok(c)
}
pub fn logout_at(home: &Path) -> Result<()> {
    match std::fs::remove_file(home.join(CREDENTIALS_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
#[cfg(windows)]
fn crypt(data: &[u8], decrypt: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        if decrypt {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    ensure!(
        ok != 0,
        "Windows DPAPI 无法处理凭据，请用原 Windows 用户重新登录"
    );
    let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) }.zeroize();
    unsafe {
        LocalFree(output.pbData as _);
    };
    Ok(out)
}
#[cfg(windows)]
pub(crate) fn protect(data: &[u8]) -> Result<Vec<u8>> {
    crypt(data, false)
}
#[cfg(windows)]
pub(crate) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    crypt(data, true)
}
#[cfg(unix)]
pub(crate) fn protect(data: &[u8]) -> Result<Vec<u8>> {
    // On Unix platforms, credentials are protected via 0600 file permissions in atomic_write_secret.
    Ok(data.to_vec())
}
#[cfg(unix)]
pub(crate) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}
#[cfg(not(any(windows, unix)))]
pub(crate) fn protect(_: &[u8]) -> Result<Vec<u8>> {
    anyhow::bail!("当前平台暂不支持 XJCode 凭据存储")
}
#[cfg(not(any(windows, unix)))]
pub(crate) fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
    anyhow::bail!("当前平台暂不支持 XJCode 凭据存储")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secrets_are_redacted() {
        let c = Credentials {
            access_key: "test-access".into(),
            secret: "test-secret".into(),
            account_id: "test-account".into(),
        };
        assert!(!format!("{c:?}").contains("test"));
    }
    #[test]
    fn cfb_roundtrip_matches_portal() {
        let tenant = "tenant-fixture";
        let key = Sha256::digest(tenant.as_bytes());
        let iv = [3u8; 16];
        let mut text = b"fixture-secret-123".to_vec();
        cfb_mode::Encryptor::<aes::Aes256>::new_from_slices(&key, &iv)
            .unwrap()
            .encrypt(&mut text);
        let mut bytes = iv.to_vec();
        bytes.extend(text);
        let encoded = format!(
            "{}{}",
            "$aes-cfb$",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        assert_eq!(
            decode_secret(&encoded, tenant).unwrap(),
            "fixture-secret-123"
        );
        assert!(decode_secret("$sm4$unexpected", tenant).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn vault_roundtrip_and_tamper() {
        let dir = tempfile::tempdir().unwrap();
        let c = Credentials {
            access_key: "fixture-access".into(),
            secret: "fixture-secret".into(),
            account_id: "fixture-account".into(),
        };
        save_at(dir.path(), &c).unwrap();
        assert_eq!(load_at(dir.path()).unwrap().secret, c.secret);
        let p = dir.path().join("credentials.dpapi");
        let mut raw = std::fs::read(&p).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("fixture-secret"));
        let last = raw.len() - 1;
        raw[last] ^= 42;
        std::fs::write(p, raw).unwrap();
        assert!(load_at(dir.path()).is_err());
        logout_at(dir.path()).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn campus_session_is_encrypted_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let c = Credentials { access_key: WEB_SESSION.into(), secret: serde_json::to_string(&WebSession { iam_cookie:"session=iam-test-secret".into(), aigw_cookie:"session=aigw-test-secret".into(), csrf:"csrf-test-secret".into() }).unwrap(), account_id:"fixture-account".into() };
        save_at(dir.path(), &c).unwrap();
        let raw = std::fs::read(dir.path().join("credentials.dpapi")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("test-secret"));
        let restored = load_at(dir.path()).unwrap();
        let session=restored.web_session().unwrap().unwrap();
        assert_eq!(session.iam_cookie,"session=iam-test-secret");
        assert_eq!(session.aigw_cookie,"session=aigw-test-secret");
        assert_eq!(session.csrf,"csrf-test-secret");
    }

    #[cfg(unix)]
    #[test]
    fn unix_credentials_roundtrip_and_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let c = Credentials {
            access_key: "fixture-access".into(),
            secret: "fixture-secret".into(),
            account_id: "fixture-account".into(),
        };
        save_at(dir.path(), &c).unwrap();
        let meta = std::fs::metadata(dir.path().join(CREDENTIALS_FILE)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let restored = load_at(dir.path()).unwrap();
        assert_eq!(restored.access_key, c.access_key);
        assert_eq!(restored.secret, c.secret);
        assert_eq!(restored.account_id, c.account_id);
        logout_at(dir.path()).unwrap();
        assert!(load_at(dir.path()).is_err());
    }
}
