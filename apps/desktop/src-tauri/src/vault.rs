//! Per-user encrypted password vault. Nothing except DPAPI ciphertext reaches disk.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::Write,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[repr(C)]
struct Blob {
    len: u32,
    data: *mut u8,
}

#[link(name = "Crypt32")]
extern "system" {
    fn CryptProtectData(
        input: *const Blob,
        description: *const u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *const c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        input: *const Blob,
        description: *mut *mut u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *const c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
}
#[link(name = "Kernel32")]
extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn ReplaceFileW(
        replaced: *const u16,
        replacement: *const u16,
        backup: *const u16,
        flags: u32,
        exclude: *mut c_void,
        reserved: *mut c_void,
    ) -> i32;
}

fn crypt(bytes: &[u8], decrypt: bool) -> Result<Vec<u8>, String> {
    let len = u32::try_from(bytes.len()).map_err(|_| "密码库过大".to_string())?;
    let source = Blob {
        len,
        data: bytes.as_ptr() as *mut u8,
    };
    let mut output = Blob {
        len: 0,
        data: std::ptr::null_mut(),
    };
    let result = unsafe {
        if decrypt {
            CryptUnprotectData(
                &source,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                1,
                &mut output,
            )
        } else {
            CryptProtectData(
                &source,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                1,
                &mut output,
            )
        }
    };
    if result == 0 {
        return Err("密码库加密或解密失败；请检查当前 Windows 用户权限".into());
    }
    let encrypted =
        unsafe { std::slice::from_raw_parts(output.data, output.len as usize).to_vec() };
    unsafe {
        LocalFree(output.data.cast());
    }
    Ok(encrypted)
}

#[derive(Default, Serialize, Deserialize)]
struct Vault {
    entries: Vec<Entry>,
    auto_fill: bool,
    ask_save: bool,
    last_id: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    id: String,
    label: String,
    password: String,
    last_used: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
fn fresh_id() -> String {
    format!(
        "{}-{}-{}",
        now(),
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
fn load(path: &Path) -> Result<Vault, String> {
    if !path.exists() {
        return Ok(Vault::default());
    }
    let ciphertext = fs::read(path).map_err(|_| "无法读取密码库".to_string())?;
    if ciphertext.is_empty() || ciphertext.len() > 16 * 1024 * 1024 {
        return Err("密码库已损坏，保留原文件，不会覆盖".into());
    }
    let plaintext =
        crypt(&ciphertext, true).map_err(|_| "密码库无法解密，保留原文件，不会覆盖".to_string())?;
    serde_json::from_slice(&plaintext)
        .map_err(|_| "密码库数据已损坏，保留原文件，不会覆盖".to_string())
}
fn save(path: &Path, vault: &Vault) -> Result<(), String> {
    let plaintext = serde_json::to_vec(vault).map_err(|_| "密码库序列化失败".to_string())?;
    let encrypted = crypt(&plaintext, false)?;
    let parent = path.parent().ok_or("密码库路径无效")?;
    fs::create_dir_all(parent).map_err(|_| "无法创建密码库目录".to_string())?;
    let temporary = parent.join(format!(".passwords-{}.tmp", fresh_id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| "无法保存密码库".to_string())?;
        file.write_all(&encrypted)
            .and_then(|_| file.sync_all())
            .map_err(|_| "无法保存密码库".to_string())?;
        drop(file);
        if path.exists() {
            if unsafe {
                ReplaceFileW(
                    wide(path).as_ptr(),
                    wide(&temporary).as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err("无法原子更新密码库，原文件已保留".into());
            }
        } else {
            fs::rename(&temporary, path).map_err(|_| "无法创建密码库".to_string())?;
        }
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

/// The caller holds the app-wide vault mutex across this entire read/modify/write operation.
pub fn command(path: &Path, name: &str, payload: Value) -> Result<Value, String> {
    let mut vault = load(path)?;
    match name {
        "vault_list" => Ok(json!({
            "entries": vault.entries.iter().map(|entry| json!({"id":entry.id,"label":entry.label,"last_used":entry.last_used})).collect::<Vec<_>>(),
            "auto_fill":vault.auto_fill,"ask_save":vault.ask_save,"last_id":vault.last_id
        })),
        "vault_read" => {
            let id = payload["id"].as_str().ok_or("缺少密码编号")?;
            vault
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| json!(entry.password))
                .ok_or_else(|| "密码不存在".into())
        }
        "vault_save" => {
            let label = payload["label"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or("请输入密码标签")?;
            let password = payload["password"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or("请输入密码")?;
            let requested_id = payload["id"].as_str().filter(|v| !v.is_empty());
            let index = if let Some(id) = requested_id {
                Some(
                    vault
                        .entries
                        .iter()
                        .position(|entry| entry.id == id)
                        .ok_or("密码不存在")?,
                )
            } else {
                vault
                    .entries
                    .iter()
                    .position(|entry| entry.password == password)
            };
            let id = if let Some(index) = index {
                vault.entries[index].label = label.into();
                vault.entries[index].password = password.into();
                vault.entries[index].id.clone()
            } else {
                let id = fresh_id();
                vault.entries.push(Entry {
                    id: id.clone(),
                    label: label.into(),
                    password: password.into(),
                    last_used: 0,
                });
                id
            };
            // Updating an existing entry must not leave a duplicate plaintext password.
            vault
                .entries
                .retain(|entry| entry.id == id || entry.password != password);
            save(path, &vault)?;
            Ok(json!(id))
        }
        "vault_delete" => {
            let ids = payload["ids"].as_array().ok_or("缺少删除列表")?;
            if ids.iter().any(|id| id.as_str().is_none()) {
                return Err("密码编号无效".into());
            }
            vault
                .entries
                .retain(|entry| !ids.iter().any(|id| id.as_str() == Some(entry.id.as_str())));
            if vault.last_id.as_ref().is_some_and(|id| {
                ids.iter()
                    .any(|candidate| candidate.as_str() == Some(id.as_str()))
            }) {
                vault.last_id = None;
            }
            save(path, &vault)?;
            Ok(Value::Null)
        }
        "vault_settings" => {
            vault.auto_fill = payload["auto_fill"].as_bool().ok_or("自动填充设置无效")?;
            vault.ask_save = payload["ask_save"].as_bool().ok_or("保存提醒设置无效")?;
            save(path, &vault)?;
            Ok(Value::Null)
        }
        "vault_used" => {
            let id = payload["id"].as_str().ok_or("缺少密码编号")?;
            let entry = vault
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or("密码不存在")?;
            entry.last_used = now();
            vault.last_id = Some(id.into());
            save(path, &vault)?;
            Ok(Value::Null)
        }
        _ => Err("未知密码库操作".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_dpapi_vault_roundtrip_and_corruption() {
        let root = std::env::temp_dir().join(format!("quickextract-vault-test-{}", fresh_id()));
        let path = root.join("passwords.dat");
        let save_entry = |id: Option<&str>, label: &str, password: &str| {
            command(
                &path,
                "vault_save",
                json!({"id":id,"label":label,"password":password}),
            )
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
        };
        let id = save_entry(None, "中文标签", "测试密码α-123");
        assert_eq!(id, save_entry(None, "更新标签", "测试密码α-123"));
        assert_eq!(
            command(&path, "vault_list", json!({})).unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            command(&path, "vault_read", json!({"id":id})).unwrap(),
            "测试密码α-123"
        );
        assert!(!fs::read(&path)
            .unwrap()
            .windows("测试密码α-123".len())
            .any(|v| v == "测试密码α-123".as_bytes()));
        save_entry(Some(&id), "已修改", "新密码β");
        command(
            &path,
            "vault_settings",
            json!({"auto_fill":true,"ask_save":true}),
        )
        .unwrap();
        command(&path, "vault_used", json!({"id":id})).unwrap();
        assert_eq!(
            command(&path, "vault_list", json!({})).unwrap()["last_id"],
            id
        );
        assert!(load(&path).unwrap().auto_fill);
        command(&path, "vault_delete", json!({"ids":[id]})).unwrap();
        assert!(load(&path).unwrap().entries.is_empty());
        fs::write(&path, b"corrupt").unwrap();
        assert!(command(&path, "vault_save", json!({"label":"x","password":"y"})).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"corrupt");
        fs::remove_dir_all(root).unwrap();
    }
}
