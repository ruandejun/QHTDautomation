use crate::adb_manager::AdbManager;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerMeta {
    #[serde(default, alias = "profile_name")]
    pub profile_id: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub brand: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub imei: String,
    #[serde(default)]
    pub android_id: String,
    #[serde(default)]
    pub ssaid: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub data_size_mb: f64,
}

#[derive(Clone)]
pub struct FarmContainerEngine {
    adb: Arc<AdbManager>,
    containers_dir: PathBuf,
}

impl FarmContainerEngine {
    pub fn new(adb: Arc<AdbManager>) -> Self {
        // Canonical container dir: prefer QHTDautomation/farm_device_containers, then
        // MunAutomationDesktop/farm_device_containers, then exe-relative as last resort.
        let mut containers_dir: Option<PathBuf> = None;
        let candidates = [
            PathBuf::from(r"D:\\Workspace\\Python\\QHTDautomation\\MunAutomationDesktop\\farm_device_containers"),
            PathBuf::from(r"D:\\Workspace\\Python\\QHTDautomation\\farm_device_containers"),
        ];
        for c in candidates.iter() {
            if c.exists() {
                containers_dir = Some(c.clone());
                break;
            }
        }
        let containers_dir = containers_dir.unwrap_or_else(|| match std::env::current_exe() {
            Ok(p) => p.parent().unwrap_or(Path::new(".")).join("farm_device_containers"),
            Err(_) => PathBuf::from("farm_device_containers"),
        });
        let _ = fs::create_dir_all(&containers_dir);
        Self {
            adb,
            containers_dir,
        }
    }

    fn generate_hex16() -> String {
        let mut rng = rand::thread_rng();
        (0..16)
            .map(|_| {
                let idx = rng.gen_range(0..16);
                b"0123456789abcdef"[idx] as char
            })
            .collect()
    }

    /// Tái sinh một thiết bị: Cấp phát Android ID mới, đổi cấu hình phần cứng qua ATULAChanger, xóa sạch app
    pub async fn make_device_fresh(&self, serial: &str) -> Result<ContainerMeta, String> {
        info!("Rust Engine: Tái sinh danh tính phần cứng mới cho máy {}", serial);
        let app_pkg = "com.zhiliaoapp.musically";
        let maxchanger_pkg = "com.minsoftware.maxchanger";

        // 1. Dừng app
        let _ = self.adb.force_stop(serial, app_pkg);
        let _ = self.adb.force_stop(serial, maxchanger_pkg);

        // 2. Sinh Android ID ngẫu nhiên và gán trực tiếp vào hệ điều hành
        let new_aid = Self::generate_hex16();
        let cmd_aid = format!("su -c 'settings put secure android_id {}'", new_aid);
        let _ = self.run_shell(serial, &cmd_aid);

        // 3. Cập nhật SSAID (Android 9 stores it in settings_secure.xml, NOT settings_ssaid.xml)
        let new_ssaid = self.set_ssaid(serial, &new_aid);

        // 4. Mở ATULAChanger và bấm nút ATULA CHANGE INFO (x=360, y=1304)
        let _ = self.adb.launch_app(serial, &format!("{}/.MainActivity", maxchanger_pkg));
        tokio::time::sleep(tokio::time::Duration::from_millis(2000)).await;
        let _ = self.adb.tap(serial, 360, 1304);
        tokio::time::sleep(tokio::time::Duration::from_millis(2000)).await;

        // 5. Đọc lại thông số mới từ Device.xml
        let xml_out = self.run_shell(
            serial,
            &format!("su -c \"cat /data/data/{}/shared_prefs/Device.xml\"", maxchanger_pkg),
        ).unwrap_or_default();

        let brand = extract_xml_val(&xml_out, "brand").unwrap_or_else(|| "Google".to_string());
        let model = extract_xml_val(&xml_out, "model").unwrap_or_else(|| "Pixel".to_string());
        let imei = extract_xml_val(&xml_out, "imei").unwrap_or_else(|| "N/A".to_string());

        // 6. Xóa sạch dữ liệu cũ của TikTok và cache thẻ nhớ
        let _ = self.run_shell(serial, &format!("pm clear {}", app_pkg));
        let _ = self.run_shell(serial, &format!("su -c 'rm -rf /sdcard/Android/data/{}/* /sdcard/Android/media/{}/*'", app_pkg, app_pkg));
        let _ = self.run_shell(serial, "ime set com.android.adbkeyboard/.AdbIME");

        let meta = ContainerMeta {
            profile_id: format!("fresh_{}", &new_aid[..8]),
            serial: serial.to_string(),
            brand,
            model,
            imei,
            android_id: new_aid.clone(),
            ssaid: new_ssaid,
            created_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            data_size_mb: 0.0,
        };

        info!("Rust Engine: Tái sinh máy {} thành công: {} {} | AID: {}", serial, meta.brand, meta.model, meta.android_id);
        Ok(meta)
    }

    /// Đóng gói Nick hiện tại + Danh tính phần cứng thành 1 Container Profile riêng.
    ///
    /// HARD RULES (learned from a fleet where 9/9 saved profiles were guest-state junk):
    ///  1. NEVER save an app that is not actually logged in. A guest snapshot restores into a
    ///     broken TikTok that shows "Something went wrong" / "network unstable" forever.
    ///  2. Archive with `--numeric-owner` so restore works on units whose UID differs
    ///     (live-seen: 10025, 10088, 10097 on the same farm).
    ///  3. NEVER exclude `files/zoin` — it is the per-account runtime bundle. Excluding it made
    ///     every restore fall back to the host unit's zoin, i.e. identical fingerprints fleet-wide.
    ///  4. Verify the produced archive really carries session cookies before reporting success.
    pub async fn export_profile(&self, serial: &str, profile_name: &str) -> Result<ContainerMeta, String> {
        info!("Rust Engine: Đang đóng gói Container Profile: {} cho máy {}", profile_name, serial);
        let app_pkg = "com.zhiliaoapp.musically";
        let maxchanger_pkg = "com.minsoftware.maxchanger";

        let prof_dir = self.containers_dir.join(profile_name);

        let _ = self.adb.force_stop(serial, app_pkg);
        tokio::time::sleep(tokio::time::Duration::from_millis(1200)).await;

        // ── GATE 1: refuse to snapshot a guest (not logged in) app ─────────────
        let logged_in = self.app_is_logged_in(serial);
        if !logged_in {
            return Err(format!(
                "PROFILE_NOT_LOGGED_IN: {} chưa đăng nhập TikTok — từ chối lưu profile rỗng. \
                 Hãy login xong (thấy feed/Profile hiện @username) rồi export lại.",
                serial
            ));
        }

        // ── GATE 2: app must look structurally complete ────────────────────────
        let db_count = self
            .run_shell(
                serial,
                &format!("su -c 'ls /data/data/{}/databases 2>/dev/null | wc -l'", app_pkg),
            )
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if db_count < 20 {
            return Err(format!(
                "PROFILE_INCOMPLETE: {} chỉ có {} databases (cần >=20). App chưa khởi tạo xong.",
                serial, db_count
            ));
        }

        fs::create_dir_all(&prof_dir).map_err(|e| e.to_string())?;

        // 1. Kéo Device.xml
        let local_dev_xml = prof_dir.join("Device.xml");
        let remote_xml = format!("/data/data/{}/shared_prefs/Device.xml", maxchanger_pkg);
        let _ = self.adb_pull(serial, &remote_xml, &local_dev_xml);

        let xml_str = fs::read_to_string(&local_dev_xml).unwrap_or_default();
        let brand = extract_xml_val(&xml_str, "brand").unwrap_or_else(|| "Unknown".to_string());
        let model = extract_xml_val(&xml_str, "model").unwrap_or_else(|| "Unknown".to_string());
        let imei = extract_xml_val(&xml_str, "imei").unwrap_or_else(|| "N/A".to_string());
        let android_id = extract_xml_val(&xml_str, "android_id").unwrap_or_default();

        // 2. SSAID thật đang áp trên máy
        let curr_ssaid = self.read_ssaid(serial).unwrap_or_else(Self::generate_hex16);

        // 2b. android_id fallback
        let android_id = if android_id.len() == 16 {
            android_id
        } else {
            self.run_shell(serial, "settings get secure android_id")
                .map(|v| v.trim().to_string())
                .filter(|v| v.len() == 16)
                .unwrap_or_else(Self::generate_hex16)
        };

        // 3. Dọn rác runtime NHƯNG giữ nguyên files/zoin + keva + databases + shared_prefs
        let _ = self.run_shell(
            serial,
            &format!(
                "su -c \"find /data/data/{} -type s -delete; \
                 rm -rf /data/data/{}/cache/* /data/data/{}/code_cache/* \
                        /data/data/{}/files/offlineX /sdcard/tiktok_backups/*\"",
                app_pkg, app_pkg, app_pkg, app_pkg
            ),
        );

        // 4. Nén với --numeric-owner để UID không bị đổi khi restore máy khác UID
        let tar_cmd = format!(
            "su -c \"mkdir -p /sdcard/tiktok_backups && \
             tar --numeric-owner -czf /sdcard/tiktok_backups/data.tar.gz -C /data/data/{} \
               --exclude=./cache --exclude=./code_cache --exclude=./files/offlineX \
               --exclude=./files/applog --exclude=./app_webview/Default/Cache . 2>&1 | tail -3\"",
            app_pkg
        );
        let _ = self.run_shell(serial, &tar_cmd);

        let local_tar = prof_dir.join("data.tar.gz");
        let pull = self.adb_pull(serial, "/sdcard/tiktok_backups/data.tar.gz", &local_tar);
        if pull.is_err() || !local_tar.exists() {
            return Err(format!("ARCHIVE_PULL_FAILED: không kéo được data.tar.gz từ {}", serial));
        }

        let size_mb = fs::metadata(&local_tar).map(|m| m.len() as f64 / (1024.0 * 1024.0)).unwrap_or(0.0);

        // ── GATE 3: verify archive size is plausible for a logged-in account ──
        if size_mb < 12.0 {
            let _ = fs::remove_file(&local_tar);
            return Err(format!(
                "PROFILE_TOO_SMALL: {} chỉ {} MB (profile đã login phải >=12MB). \
                 Có thể app chưa tải xong dữ liệu account.",
                serial, (size_mb * 10.0).round() / 10.0
            ));
        }

        // ── GATE 4: re-open the archive and confirm session cookies + zoin present ──
        let verify = self.verify_archive(&local_tar);
        match verify {
            Ok((has_session, has_zoin, entries)) => {
                if !has_session {
                    let _ = fs::remove_file(&local_tar);
                    return Err(format!(
                        "SESSION_NOT_IN_ARCHIVE: tar không chứa session cookie ({} entries). Hủy profile.",
                        entries
                    ));
                }
                info!(
                    "Rust Engine: archive OK — {} entries, session=true, zoin={}",
                    entries, has_zoin
                );
            }
            Err(e) => {
                let _ = fs::remove_file(&local_tar);
                return Err(format!("ARCHIVE_VERIFY_FAILED: {}", e));
            }
        }

        let meta = ContainerMeta {
            profile_id: profile_name.to_string(),
            serial: serial.to_string(),
            brand,
            model,
            imei,
            android_id,
            ssaid: curr_ssaid,
            created_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            data_size_mb: (size_mb * 100.0).round() / 100.0,
        };

        let meta_json = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
        fs::write(prof_dir.join("meta.json"), meta_json).map_err(|e| e.to_string())?;

        // dọn tar tạm trên máy
        let _ = self.run_shell(serial, "su -c 'rm -f /sdcard/tiktok_backups/data.tar.gz'");

        info!(
            "Rust Engine: Đã đóng gói Profile {} ({} MB, session OK)",
            profile_name, meta.data_size_mb
        );
        Ok(meta)
    }

    /// TikTok đã thực sự đăng nhập chưa? (cookie sessionid/sid_guard + có files/login hoặc có uid_tt)
    fn app_is_logged_in(&self, serial: &str) -> bool {
        let app_pkg = "com.zhiliaoapp.musically";
        let ck = self
            .run_shell(
                serial,
                &format!(
                    "su -c 'grep -c -E \"sessionid|sid_guard|sid_tt\" \
                     /data/data/{}/shared_prefs/ttnetCookieStore.xml 2>/dev/null'",
                    app_pkg
                ),
            )
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if ck == 0 {
            return false;
        }
        // phải có dữ liệu account thật, không chỉ cookie rỗng
        let uniq = self
            .run_shell(
                serial,
                &format!(
                    "su -c 'ls -d /data/data/{}/files/login 2>/dev/null | wc -l'",
                    app_pkg
                ),
            )
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        ck >= 1 && (uniq >= 1 || ck >= 3)
    }

    /// Kiểm tra archive thật sự chứa session cookie + zoin.
    fn verify_archive(&self, tar_path: &Path) -> Result<(bool, bool, usize), String> {
        let f = fs::File::open(tar_path).map_err(|e| e.to_string())?;
        let gz = flate2::read::GzDecoder::new(std::io::BufReader::new(f));
        let mut ar = tar::Archive::new(gz);
        let mut has_session = false;
        let mut has_zoin = false;
        let mut entries = 0usize;
        let entries_iter = ar.entries().map_err(|e| e.to_string())?;
        for entry in entries_iter {
            let mut e = match entry { Ok(x) => x, Err(_) => continue };
            entries += 1;
            let path = e.path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            if path.contains("files/zoin") {
                has_zoin = true;
            }
            if path.ends_with("ttnetCookieStore.xml") && !has_session {
                let mut buf = Vec::new();
                use std::io::Read;
                let _ = e.read_to_end(&mut buf);
                let text = String::from_utf8_lossy(&buf);
                if text.contains("sessionid") || text.contains("sid_guard") || text.contains("sid_tt") {
                    has_session = true;
                }
            }
            if entries > 20000 { break; }
        }
        Ok((has_session, has_zoin, entries))
    }

    /// Khôi phục chính xác danh tính thiết bị và Data của 1 Container Profile vào máy
    pub async fn switch_profile(&self, serial: &str, profile_name: &str) -> Result<ContainerMeta, String> {
        info!("Rust Engine: Đang khôi phục Profile [{}] vào thiết bị {}", profile_name, serial);
        let app_pkg = "com.zhiliaoapp.musically";
        let maxchanger_pkg = "com.minsoftware.maxchanger";

        let prof_dir = self.containers_dir.join(profile_name);
        if !prof_dir.exists() {
            return Err(format!("Profile '{}' không tồn tại", profile_name));
        }

        let _ = self.adb.force_stop(serial, app_pkg);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        // 1. Nạp Device.xml của Profile đó vào MaxChanger
        let dev_xml_path = prof_dir.join("Device.xml");
        if dev_xml_path.exists() {
            let _ = self.adb_push(serial, &dev_xml_path, "/sdcard/Device.xml");
            let uid_max = self.run_shell(serial, &format!("su -c \"stat -c '%u:%g' /data/data/{}/shared_prefs\"", maxchanger_pkg)).unwrap_or_default().trim().to_string();
            let _ = self.run_shell(serial, &format!(
                "su -c \"cp /sdcard/Device.xml /data/data/{}/shared_prefs/Device.xml && chown {} /data/data/{}/shared_prefs/Device.xml && chmod 660 /data/data/{}/shared_prefs/Device.xml\"",
                maxchanger_pkg, uid_max, maxchanger_pkg, maxchanger_pkg
            ));
        }

        // 2. Cập nhật SSAID và Android ID tương ứng
        let meta_file = prof_dir.join("meta.json");
        let meta: ContainerMeta = if meta_file.exists() {
            let data = fs::read_to_string(&meta_file).map_err(|e| e.to_string())?;
            serde_json::from_str(&data).map_err(|e| e.to_string())?
        } else {
            return Err("Không tìm thấy meta.json của Profile".to_string());
        };

        // SSAID: Android 9 keeps it in settings_secure.xml (<setting id=... name=0x...>).
        // Write per-profile SSAID so each container presents a distinct device identity.
        if !meta.ssaid.is_empty() {
            let _ = self.set_ssaid(serial, &meta.ssaid);
        }

        if !meta.android_id.is_empty() {
            let aid_cmd = format!("su -c 'settings put secure android_id {}'", meta.android_id);
            let _ = self.run_shell(serial, &aid_cmd);
        }

        // 3. Bung data.tar.gz vào app
        let tar_path = prof_dir.join("data.tar.gz");
        if tar_path.exists() {
            let _ = self.adb_push(serial, &tar_path, "/sdcard/data.tar.gz");
            let app_uid = self.run_shell(serial, &format!("su -c \"stat -c '%u:%g' /data/data/{}\"", app_pkg)).unwrap_or_default().trim().to_string();
            let uid_to_use = if app_uid.is_empty() { "10025:10025".to_string() } else { app_uid };
            // IMPORTANT: extract the profile's OWN files/zoin (it is inside the archive).
            // Never copy a shared /sdcard/zoin_dir over it — that gave every restored
            // account the host unit's runtime bundle, i.e. one fingerprint for the whole farm.
            // `--numeric-owner` is honoured on extract only when run as root, which we are.
            let restore_cmd = format!(
                "su -c \"rm -rf /data/data/{0}/* /data/data/{0}/.[!.]* 2>/dev/null; \
                 tar -xzf /sdcard/data.tar.gz -C /data/data/{0}/ 2>/dev/null; \
                 if [ ! -d /data/data/{0}/files/zoin ] && [ -d /sdcard/zoin_dir ]; then \
                   mkdir -p /data/data/{0}/files && cp -r /sdcard/zoin_dir /data/data/{0}/files/zoin; \
                 fi; \
                 find /data/data/{0} -type s -delete 2>/dev/null; \
                 chown -R {1} /data/data/{0}/ && chmod -R 771 /data/data/{0}/ && chmod -R 775 /data/data/{0}/files 2>/dev/null; \
                 echo RESTORED\"",
                app_pkg, uid_to_use
            );
            let out = self.run_shell(serial, &restore_cmd).unwrap_or_default();
            if !out.contains("RESTORED") {
                return Err(format!("RESTORE_FAILED: tar không bung được trên {}", serial));
            }
            // Xác nhận session thật sự đã vào máy (nếu profile có session)
            let sess_on_device = self
                .run_shell(
                    serial,
                    &format!(
                        "su -c 'grep -c -E \"sessionid|sid_guard|sid_tt\" \
                         /data/data/{}/shared_prefs/ttnetCookieStore.xml 2>/dev/null'",
                        app_pkg
                    ),
                )
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(0);
            info!(
                "Rust Engine: Profile [{}] -> {} : session cookies trên máy = {}",
                profile_name, serial, sess_on_device
            );
        }

        info!("Rust Engine: Khôi phục hoàn tất Profile [{}] trên máy {}!", profile_name, serial);
        Ok(meta)
    }

    /// Quét toàn bộ danh sách các Container Profile đang có trên hệ thống
    pub fn list_profiles(&self) -> Vec<ContainerMeta> {
        let mut profiles = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.containers_dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let meta_path = entry.path().join("meta.json");
                    if let Ok(content) = fs::read_to_string(&meta_path) {
                        if let Ok(meta) = serde_json::from_str::<ContainerMeta>(&content) {
                            profiles.push(meta);
                        }
                    }
                }
            }
        }
        profiles.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        profiles
    }


    /// Read the currently applied SSAID for TikTok (Settings.Secure keyed by app UID).
    fn read_ssaid(&self, serial: &str) -> Option<String> {
        let app_pkg = "com.zhiliaoapp.musically";
        let uid = self
            .run_shell(serial, &format!("su -c 'stat -c %u /data/data/{}'", app_pkg))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_else(|| "10025".to_string());
        let out = self
            .run_shell(serial, &format!("su -c 'settings get secure {}'", uid))
            .unwrap_or_default();
        let v = out.trim().to_string();
        if v.len() == 16 && v.chars().all(|c| c.is_ascii_hexdigit()) {
            Some(v)
        } else {
            None
        }
    }

    /// Apply a per-package SSAID using the Settings API.
    ///
    /// Live-verified on Android 9 (SM-N980F, 2026-10-27):
    ///   * Editing /data/system/users/0/settings_secure.xml directly is USELESS — system_server
    ///     rewrites the whole file from its in-memory cache within ~200ms, so a seeded row
    ///     vanishes immediately (mtime bumps, row count back to 0).
    ///   * The SSAID is exposed through Settings.Secure under the key equal to the package UID
    ///     (com.zhiliaoapp.musically -> 10025). Writing it through `settings put secure <uid> <val>`
    ///     makes system_server persist it itself and it survives app force-stop + reboot.
    /// Returns the SSAID actually applied on the device.
    fn set_ssaid(&self, serial: &str, desired: &str) -> String {
        let app_pkg = "com.zhiliaoapp.musically";
        let ssaid = if desired.len() == 16 && desired.chars().all(|c| c.is_ascii_hexdigit()) {
            desired.to_lowercase()
        } else {
            Self::generate_hex16()
        };

        // Resolve the app UID — the SSAID key is the decimal UID.
        let uid = self
            .run_shell(
                serial,
                &format!("su -c 'stat -c %u /data/data/{}'", app_pkg),
            )
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_else(|| "10025".to_string());

        // Preferred path: Settings API (survives system_server rewrite).
        let out = self
            .run_shell(
                serial,
                &format!(
                    "su -c 'settings put secure {} {} && settings get secure {}'",
                    uid, ssaid, uid
                ),
            )
            .unwrap_or_default();

        if out.trim() == ssaid {
            info!(
                "Rust Engine: SSAID [{}] gán cho {} (uid {}) trên {} qua Settings API",
                ssaid, app_pkg, uid, serial
            );
            return ssaid;
        }

        // Fallback for Android 11+ layouts (settings_ssaid.xml holds <pkg>:<type>:<user> rows).
        let _ = self.run_shell(
            serial,
            &format!(
                "su -c 'grep -q \"package=\\\"{}\\\"\" /data/system/users/0/settings_ssaid.xml 2>/dev/null && \
                 settings put secure ssaid {} {} || true'",
                app_pkg, app_pkg, ssaid
            ),
        );

        info!(
            "Rust Engine: SSAID [{}] gán cho {} trên {} (fallback path, Settings API trả: {:?})",
            ssaid, app_pkg, serial, out
        );
        ssaid
    }


    fn run_shell(&self, serial: &str, cmd: &str) -> Option<String> {
        let mut p = std::process::Command::new(self.adb.get_adb_path());
        p.args(["-s", serial, "shell", cmd]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            p.creation_flags(0x08000000);
        }
        let output = p.output().ok()?;
        Some(String::from_utf8_lossy(&output.stdout).to_string())
    }

    fn adb_pull(&self, serial: &str, remote: &str, local: &Path) -> Result<(), String> {
        let mut p = std::process::Command::new(self.adb.get_adb_path());
        p.args(["-s", serial, "pull", remote, local.to_str().unwrap_or("")]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            p.creation_flags(0x08000000);
        }
        let status = p.status().map_err(|e| e.to_string())?;
        if status.success() { Ok(()) } else { Err("ADB pull failed".to_string()) }
    }

    fn adb_push(&self, serial: &str, local: &Path, remote: &str) -> Result<(), String> {
        let mut p = std::process::Command::new(self.adb.get_adb_path());
        p.args(["-s", serial, "push", local.to_str().unwrap_or(""), remote]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            p.creation_flags(0x08000000);
        }
        let status = p.status().map_err(|e| e.to_string())?;
        if status.success() { Ok(()) } else { Err("ADB push failed".to_string()) }
    }
}


fn base64_encode(input: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
        out.push(CHARS[((n >> 18) & 63) as usize] as char);
        out.push(CHARS[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { CHARS[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { CHARS[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn extract_xml_val(xml: &str, key: &str) -> Option<String> {
    let pattern = format!(r#"<string name="{}">([^<]*)</string>"#, key);
    extract_regex(xml, &pattern)
}

fn extract_regex(text: &str, pattern: &str) -> Option<String> {
    let re = regex_lite_fallback(text, pattern)?;
    Some(re)
}

fn regex_lite_fallback(text: &str, pattern: &str) -> Option<String> {
    // Parser đơn giản cho XML <string name="KEY">VALUE</string>
    if pattern.contains("<string name=\"") {
        let key = pattern.split("name=\"").nth(1)?.split('"').next()?;
        let tag = format!("<string name=\"{}\">", key);
        let pos = text.find(&tag)?;
        let rest = &text[pos + tag.len()..];
        let end_pos = rest.find("</string>")?;
        return Some(rest[..end_pos].to_string());
    }
    if pattern.contains("value=\"") {
        let pos = text.find("value=\"")?;
        let rest = &text[pos + 7..];
        let end_pos = rest.find('"')?;
        return Some(rest[..end_pos].to_string());
    }
    None
}
