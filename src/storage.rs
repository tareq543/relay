use crate::providers::*;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::LocalFree, Security::Cryptography::*, Storage::FileSystem::*,
};

fn protect(input: &mut [u8], encrypt: bool) -> Result<Vec<u8>> {
    let data = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &data,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &data,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        ensure!(ok != 0, "Windows could not unlock or protect Relay data");
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(bytes)
    }
}

pub(crate) fn load_private<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&protect(&mut fs::read(path)?, false)?)?)
}

pub(crate) fn save_private(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic(path, &protect(&mut serde_json::to_vec(value)?, true)?)
}

pub(crate) fn session_file(id: &str) -> Result<PathBuf> {
    ensure!(
        id.strip_prefix("relay-").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.len() <= 100
                && suffix.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        }),
        "Invalid Relay session ID"
    );
    Ok(file()?.with_file_name("sessions").join(format!("{id}.bin")))
}

pub(crate) fn dir() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?).join("Relay"))
}
fn file() -> Result<PathBuf> {
    Ok(dir()?.join("vault.bin"))
}
pub fn load() -> Result<Config> {
    let path = file()?;
    if !path.try_exists()? {
        return Ok(Config::new());
    }
    let mut c: Config = load_private(&path).context("Could not open the Relay vault")?;
    c.retain(|p, _| PROVIDERS.contains(&p.as_str()));
    for (p, pool) in &mut c {
        pool.models.retain(|m| !retired_model(p, m));
    }
    validate(&c)?;
    Ok(c)
}
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    if unsafe {
        MoveFileExW(
            wide(&tmp).as_ptr(),
            wide(path).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn save(c: Config) -> Result<()> {
    validate(&c)?;
    let vault = file()?;
    fs::create_dir_all(vault.parent().unwrap())?;
    atomic(&vault, &protect(&mut serde_json::to_vec(&c)?, true)?)?;
    let home = env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(env::var_os("USERPROFILE").context("No user home")?).join(".t3"));
    register(&home.join("userdata/settings.json"), &c)
        .context("Vault saved. Could not sync T3 Code")
}
fn register(path: &Path, c: &Config) -> Result<()> {
    let original = fs::read(path).context("Open T3 Code once before saving")?;
    // T3 Code on Windows may write settings.json with a UTF-8 BOM; serde_json rejects it.
    let (bom, body) = match original.strip_prefix(b"\xEF\xBB\xBF") {
        Some(body) => (true, body),
        None => (false, original.as_slice()),
    };
    let mut settings: Value = serde_json::from_slice(body).context("Invalid T3 settings JSON")?;
    ensure!(settings.is_object(), "Unexpected T3 settings format");
    let providers = &mut settings["providerInstances"];
    if providers.is_null() {
        *providers = json!({})
    }
    ensure!(providers.is_object(), "Unexpected provider settings");
    let slot = &mut providers["acpRegistry_relay"];
    let exe = env::current_exe()?;
    ensure!(slot.is_null() || (slot["driver"] == "acpRegistry"
        && slot["displayName"] == "Relay" && slot["config"]["source"] == "local"
        && slot["config"]["commandArgs"] == json!(["acp"])),
        "The Relay provider slot belongs to a different provider");
    let models = enabled_model_ids(c);
    if slot.is_null() && models.is_empty() { return Ok(()); }
    if slot.is_null() {
        *slot = json!({"driver":"acpRegistry","displayName":"Relay","config":{"source":"local","commandPath":exe,"commandArgs":["acp"]}});
    }
    slot["config"]["commandPath"] = json!(exe);
    slot["enabled"] = json!(!models.is_empty());
    slot["config"]["customModels"] = json!(models);
    let backup = path.with_extension("pre-relay.json");
    if !backup.try_exists()? {
        fs::write(backup, &original)?
    }
    ensure!(
        original == fs::read(path)?,
        "T3 settings changed. Save again"
    );
    let mut out = Vec::from(if bom { &b"\xEF\xBB\xBF"[..] } else { &[][..] });
    out.extend_from_slice(&serde_json::to_vec_pretty(&settings)?);
    atomic(path, &out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut enc = protect(&mut b"sample".to_vec(), true).unwrap();
        assert_ne!(enc, b"sample");
        assert_eq!(protect(&mut enc, false).unwrap(), b"sample")
    }
    #[test]
    fn isolated_registration() {
        let path = env::temp_dir().join(format!("relay-test-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let f = path.join("settings.json");
        fs::write(&f, r#"{"other":9}"#).unwrap();
        let mut c = Config::new();
        c.insert(
            "Google".into(),
            Pool {
                keys: vec!["private-example".into()],
                models: vec!["gemini-helium".into()],
                ..Default::default()
            },
        );
        register(&f, &c).unwrap();
        let v: Value = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
        assert_eq!(v["other"], 9);
        assert!(!v.to_string().contains("private-example"));
        assert_eq!(
            v["providerInstances"]["acpRegistry_relay"]["config"]["customModels"][0],
            "Google/gemini-helium"
        );
        let mut moved = v;
        moved["providerInstances"]["acpRegistry_relay"]["config"]["commandPath"] = json!("old/Relay.exe");
        fs::write(&f, serde_json::to_vec(&moved).unwrap()).unwrap();
        register(&f, &c).unwrap();
        let migrated: Value = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
        assert_eq!(migrated["providerInstances"]["acpRegistry_relay"]["config"]["commandPath"], json!(env::current_exe().unwrap()));
        migrated_slot_rejects_unrelated_provider(&f, &c, migrated);
        fs::remove_file(f).unwrap();
        fs::remove_file(path.join("settings.pre-relay.json")).unwrap();
        fs::remove_dir(path).unwrap();
    }
    fn migrated_slot_rejects_unrelated_provider(f: &Path, c: &Config, mut settings: Value) {
        settings["providerInstances"]["acpRegistry_relay"]["displayName"] = json!("Other");
        fs::write(f, serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(register(f, c).is_err());
    }
    #[test]
    fn preserves_utf8_bom() {
        let path = env::temp_dir().join(format!("relay-bom-test-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let f = path.join("settings.json");
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(br#"{"other":9}"#);
        fs::write(&f, &bytes).unwrap();
        let mut c = Config::new();
        c.insert(
            "Google".into(),
            Pool {
                keys: vec!["private-example".into()],
                models: vec!["gemini-helium".into()],
                ..Default::default()
            },
        );
        register(&f, &c).unwrap();
        let written = fs::read(&f).unwrap();
        assert!(written.starts_with(b"\xEF\xBB\xBF"));
        let v: Value = serde_json::from_slice(&written[3..]).unwrap();
        assert_eq!(v["other"], 9);
        assert_eq!(
            v["providerInstances"]["acpRegistry_relay"]["config"]["customModels"][0],
            "Google/gemini-helium"
        );
        // Saving again over existing BOM file still works.
        register(&f, &c).unwrap();
        fs::remove_file(f).unwrap();
        fs::remove_file(path.join("settings.pre-relay.json")).unwrap();
        fs::remove_dir(path).unwrap();
    }
    #[test]
    fn disabled_slot_keeps_no_models() {
        let path = env::temp_dir().join(format!("relay-off-test-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let f = path.join("settings.json");
        fs::write(&f, r#"{"providerInstances":{"acpRegistry_relay":{"driver":"acpRegistry","displayName":"Relay","config":{"source":"local","commandPath":"old.exe","commandArgs":["acp"]},"enabled":true,"config2":{}}}}"#).unwrap();
        let mut c = Config::new();
        c.insert(
            "Google".into(),
            Pool {
                keys: vec!["private-example".into()],
                models: vec!["gemini-helium".into()],
                ..Default::default()
            },
        );
        c.get_mut("Google").unwrap().disabled = true;
        register(&f, &c).unwrap();
        let v: Value = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
        assert_eq!(v["providerInstances"]["acpRegistry_relay"]["enabled"], false);
        assert!(v["providerInstances"]["acpRegistry_relay"]["config"]["customModels"].as_array().unwrap().is_empty());
        fs::remove_file(&f).unwrap();
        fs::remove_file(path.join("settings.pre-relay.json")).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
