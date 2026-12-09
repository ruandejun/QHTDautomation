//! Quét iPhone cắm USB và liệt kê app đã cài (thay cho pymobiledevice3 của tool Python cũ).
//! Cần Apple Mobile Device Service (cài kèm iTunes / Apple Devices) đang chạy.

use idevice::installation_proxy::InstallationProxyClient;
use idevice::lockdown::LockdownClient;
use idevice::provider::IdeviceProvider;
use idevice::usbmuxd::{UsbmuxdAddr, UsbmuxdConnection};
use idevice::{Idevice, IdeviceError, IdeviceService};
use serde::Serialize;

/// Client thủ công cho dịch vụ com.apple.mobile.MCInstall (idevice crate chưa có sẵn).
/// Dùng đúng giao thức "Erase All Content and Settings" mà Settings app / pymobiledevice3 dùng.
struct McInstallClient {
    idevice: Idevice,
}

impl IdeviceService for McInstallClient {
    fn service_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("com.apple.mobile.MCInstall")
    }

    async fn from_stream(idevice: Idevice) -> Result<Self, IdeviceError> {
        Ok(Self { idevice })
    }
}

impl McInstallClient {
    async fn send_plist(&mut self, value: &plist::Value) -> Result<(), String> {
        let mut xml = Vec::new();
        value.to_writer_xml(&mut xml).map_err(|e| e.to_string())?;
        let len = (xml.len() as u32).to_be_bytes();
        let mut framed = Vec::with_capacity(4 + xml.len());
        framed.extend_from_slice(&len);
        framed.extend_from_slice(&xml);
        self.idevice.send_raw(&framed).await.map_err(|e| e.to_string())
    }

    async fn read_plist(&mut self) -> Result<plist::Dictionary, String> {
        let len_buf = self.idevice.read_raw(4).await.map_err(|e| e.to_string())?;
        let len = u32::from_be_bytes([len_buf[0], len_buf[1], len_buf[2], len_buf[3]]);
        let data = self.idevice.read_raw(len as usize).await.map_err(|e| e.to_string())?;
        plist::from_bytes::<plist::Value>(&data)
            .ok()
            .and_then(|v| v.into_dictionary())
            .ok_or_else(|| "Phản hồi không hợp lệ từ thiết bị.".to_string())
    }

    /// Gửi lệnh xoá toàn bộ dữ liệu + cài đặt (Erase All Content and Settings).
    /// Không thể hoàn tác: máy khởi động lại và về trạng thái như xuất xưởng.
    async fn erase_device(&mut self) -> Result<(), String> {
        let mut req = plist::Dictionary::new();
        req.insert("RequestType".into(), "EraseDevice".into());
        req.insert("PreserveDataPlan".into(), false.into());
        req.insert("DisallowProximitySetup".into(), false.into());
        self.send_plist(&plist::Value::Dictionary(req)).await?;
        let res = self.read_plist().await?;
        if let Some(err) = res.get("Error").and_then(plist_str) {
            return Err(err);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IosDevice {
    pub udid: String,
    pub name: String,
    pub product_type: String,
    pub product_version: String,
    pub serial_number: String,
    pub trusted: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct IosApp {
    pub name: String,
    pub bundle_id: String,
    pub version: String,
}

fn plist_str(v: &plist::Value) -> Option<String> {
    v.as_string().map(|s| s.to_string())
}

/// Chuyển kết quả Lookup của installation_proxy thành danh sách app, sắp theo tên.
pub fn parse_apps(apps: Vec<(String, plist::Value)>) -> Vec<IosApp> {
    let mut out: Vec<IosApp> = apps
        .into_iter()
        .map(|(bundle_id, info)| {
            let d = info.as_dictionary();
            let get = |k: &str| d.and_then(|d| d.get(k)).and_then(plist_str);
            IosApp {
                name: get("CFBundleDisplayName")
                    .or_else(|| get("CFBundleName"))
                    .unwrap_or_else(|| "N/A".to_string()),
                version: get("CFBundleShortVersionString")
                    .or_else(|| get("CFBundleVersion"))
                    .unwrap_or_else(|| "N/A".to_string()),
                bundle_id,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn friendly(e: impl std::fmt::Display) -> String {
    let s = e.to_string();
    let l = s.to_lowercase();
    if l.contains("refused") || l.contains("connect") && l.contains("27015") {
        "Không kết nối được Apple Mobile Device Service. Hãy cài iTunes / Apple Devices và bật dịch vụ."
            .to_string()
    } else {
        s
    }
}

async fn read_value(lockdown: &mut LockdownClient, key: &str) -> Option<String> {
    lockdown
        .get_value(Some(key), None)
        .await
        .ok()
        .and_then(|v| plist_str(&v))
}

pub async fn scan_devices() -> Result<Vec<IosDevice>, String> {
    let mut mux = UsbmuxdConnection::default().await.map_err(friendly)?;
    let devices = mux.get_devices().await.map_err(friendly)?;
    let mut out = Vec::new();
    for dev in devices {
        let provider = dev.to_provider(UsbmuxdAddr::default(), "mun-ipa");
        let mut info = IosDevice {
            udid: dev.udid.clone(),
            name: format!("iPhone (chưa tin cậy / {})", dev.udid.chars().take(8).collect::<String>()),
            product_type: "Unknown".into(),
            product_version: "Unknown".into(),
            serial_number: "Unknown".into(),
            trusted: false,
        };
        if let Ok(mut lockdown) = LockdownClient::connect(&provider).await {
            if let Ok(pf) = provider.get_pairing_file().await {
                if lockdown.start_session(&pf).await.is_ok() {
                    if let Some(s) = read_value(&mut lockdown, "DeviceName").await {
                        info.name = s;
                        info.trusted = true;
                    }
                    if let Some(s) = read_value(&mut lockdown, "ProductType").await {
                        info.product_type = s;
                    }
                    if let Some(s) = read_value(&mut lockdown, "ProductVersion").await {
                        info.product_version = s;
                    }
                    if let Some(s) = read_value(&mut lockdown, "SerialNumber").await {
                        info.serial_number = s;
                    }
                }
            }
        }
        out.push(info);
    }
    Ok(out)
}

pub async fn list_apps(udid: &str) -> Result<Vec<IosApp>, String> {
    let mut mux = UsbmuxdConnection::default().await.map_err(friendly)?;
    let dev = mux.get_device(udid).await.map_err(friendly)?;
    let provider = dev.to_provider(UsbmuxdAddr::default(), "mun-ipa");
    let mut client = InstallationProxyClient::connect(&provider)
        .await
        .map_err(|e| format!("Không mở được dịch vụ cài đặt trên máy (đã bấm Tin cậy chưa?): {e}"))?;
    // pymobiledevice3 dùng lệnh Browse; Lookup trên iOS mới có thể trả rỗng.
    let mut opts = plist::Dictionary::new();
    opts.insert("ApplicationType".into(), "User".into());
    opts.insert(
        "ReturnAttributes".into(),
        plist::Value::Array(
            [
                "CFBundleIdentifier",
                "CFBundleDisplayName",
                "CFBundleName",
                "CFBundleShortVersionString",
                "CFBundleVersion",
            ]
            .iter()
            .map(|s| plist::Value::String(s.to_string()))
            .collect(),
        ),
    );
    let list = client
        .browse(Some(plist::Value::Dictionary(opts)))
        .await
        .map_err(|e| e.to_string())?;
    let pairs = list
        .into_iter()
        .filter_map(|v| {
            let id = v
                .as_dictionary()
                .and_then(|d| d.get("CFBundleIdentifier"))
                .and_then(plist_str)?;
            Some((id, v))
        })
        .collect();
    Ok(parse_apps(pairs))
}

/// bundle id -> App Store ID (trackId) qua iTunes lookup.
/// Xoá toàn bộ dữ liệu + cài đặt của máy có udid (như "Cài đặt > Cài đặt chung > Chuyển hoặc Đặt lại iPhone > Xoá").
/// Hành động không thể hoàn tác, máy tự khởi động lại và về trạng thái xuất xưởng.
pub async fn erase_device(udid: &str) -> Result<(), String> {
    let mut mux = UsbmuxdConnection::default().await.map_err(friendly)?;
    let dev = mux.get_device(udid).await.map_err(friendly)?;
    let provider = dev.to_provider(UsbmuxdAddr::default(), "mun-ipa");
    let mut client = McInstallClient::connect(&provider)
        .await
        .map_err(|e| format!("Không mở được dịch vụ cấu hình trên máy: {e}"))?;
    client.erase_device().await
}

pub async fn lookup_track_id(bundle_id: &str) -> Result<String, String> {
    let url = format!("https://itunes.apple.com/lookup?bundleId={bundle_id}&entity=software");
    let resp = reqwest::get(url).await.map_err(|e| e.to_string())?;
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    data.get("results")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|i| i.get("trackId"))
        .and_then(|v| v.as_i64())
        .map(|i| i.to_string())
        .ok_or_else(|| "Không tìm thấy ứng dụng này trên App Store.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, ver: &str) -> plist::Value {
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleDisplayName".into(), name.into());
        d.insert("CFBundleShortVersionString".into(), ver.into());
        plist::Value::Dictionary(d)
    }

    #[tokio::test]
    #[ignore = "cần Apple Mobile Device Service; chạy: cargo test live_scan -- --ignored --nocapture"]
    async fn live_scan() {
        let r = scan_devices().await;
        println!("scan_devices => {:?}", r);
        assert!(r.is_ok());
        if let Some(d) = r.unwrap().first() {
            let apps = list_apps(&d.udid).await;
            match &apps {
                Ok(a) => println!("list_apps => {} app, ví dụ: {:?}", a.len(), a.iter().take(5).collect::<Vec<_>>()),
                Err(e) => println!("list_apps lỗi => {e}"),
            }
        }
    }

    #[tokio::test]
    #[ignore = "cần Apple Mobile Device Service; chạy: cargo test mcinstall_connects -- --ignored --nocapture"]
    async fn mcinstall_connects() {
        // Chỉ xác nhận mở được dịch vụ MCInstall, KHÔNG gửi lệnh EraseDevice (tránh xoá nhầm máy đang cắm).
        let r = scan_devices().await.expect("scan");
        let d = r.first().expect("có iPhone cắm");
        let mut mux = UsbmuxdConnection::default().await.unwrap();
        let dev = mux.get_device(&d.udid).await.unwrap();
        let provider = dev.to_provider(UsbmuxdAddr::default(), "t");
        let client = McInstallClient::connect(&provider).await;
        println!("MCInstall connect => {:?}", client.is_ok());
        assert!(client.is_ok());
    }

    #[test]
    fn parse_apps_sorts_and_falls_back() {
        let apps = vec![
            ("com.zalo".to_string(), app("Zalo", "1.0")),
            ("com.tiktok".to_string(), app("TikTok", "40.1")),
            ("com.x".to_string(), plist::Value::Dictionary(plist::Dictionary::new())),
        ];
        let r = parse_apps(apps);
        assert_eq!(r[0].name, "N/A");
        assert_eq!(r[1].name, "TikTok");
        assert_eq!(r[1].bundle_id, "com.tiktok");
        assert_eq!(r[1].version, "40.1");
        assert_eq!(r[2].name, "Zalo");
    }
}
