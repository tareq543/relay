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
fn file() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?)
            .join("Relay/vault.bin"),
    )
}
pub fn load() -> Result<Config> {
    let path = file()?;
    if !path.try_exists()? {
        return Ok(Config::new());
    }
    let mut c: Config = serde_json::from_slice(&protect(&mut fs::read(path)?, false)?)?;
    // Drop removed providers (e.g. NVIDIA/Groq) so old vaults load cleanly.
    c.retain(|p, _| matches!(p.as_str(), "Google" | "DeepSeek" | "TokenRouter"));
    validate(&c)?;
    Ok(c)
}
fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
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
    let mut settings: Value = serde_json::from_slice(&original)?;
    let providers = &mut settings["providerInstances"];
    if providers.is_null() {
        *providers = json!({})
    }
    ensure!(providers.is_object(), "Unexpected provider settings");
    let slot = &mut providers["acpRegistry_relay"];
    let exe = env::current_exe()?;
    ensure!(
        slot.is_null()
            || (slot["driver"] == "acpRegistry" && slot["config"]["commandPath"] == json!(exe)),
        "Another Relay provider already exists at a different path"
    );
    let models: Vec<_> = c
        .iter()
        .flat_map(|(p, b)| b.models.iter().map(move |id| format!("{p}/{id}")))
        .collect();
    if slot.is_null() && models.is_empty() {
        return Ok(());
    }
    if slot.is_null() {
        *slot = json!({"driver":"acpRegistry","displayName":"Relay","config":{"source":"local","commandPath":exe,"commandArgs":["acp"]}})
    }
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
    atomic(path, &serde_json::to_vec_pretty(&settings)?)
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
        fs::remove_file(f).unwrap();
        fs::remove_file(path.join("settings.pre-relay.json")).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
