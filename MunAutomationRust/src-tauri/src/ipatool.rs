use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use plist::{Dictionary, Value};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio::sync::Mutex;
use zip::write::SimpleFileOptions;
use zip::ZipArchive;

const USER_AGENT_CFG: &str = "Configurator/2.17 (Macintosh; OS X 15.2; 24C5089c) AppleWebKit/0620.1.16.11.6";
const DEFAULT_STOREFRONT: &str = "143441-1,29";
const AUTH_FALLBACK: &str = "https://auth.itunes.apple.com/auth/v1/native/fast";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Success { account_name: String },
    Requires2Fa,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppDetails {
    pub name: String,
    pub artist: String,
    pub icon: String,
    pub bundle_id: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionEntry {
    pub id: String,
    pub version: String,
}

#[derive(Clone)]
pub struct IpaTool {
    apple_id: String,
    password: String,
    guid: String,
    client: Client,
    pod: Option<String>,
    storefront: String,
    auth_headers: HeaderMap,
    account_name: String,
    is_authenticated: bool,
}

pub type SharedIpaTool = Arc<Mutex<Option<IpaTool>>>;

pub fn extract_app_id(url_or_id: &str) -> String {
    let url_or_id = url_or_id.trim();
    if !url_or_id.is_empty() && url_or_id.chars().all(|c| c.is_ascii_digit()) {
        return url_or_id.to_string();
    }
    if let Some(idx) = url_or_id.rfind("id") {
        let part = &url_or_id[idx + 2..];
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return digits;
        }
    }
    String::new()
}

pub fn generate_guid(apple_id: &str) -> String {
    const DEFAULT_GUID: &str = "000C2941396B";
    const GUID_DEFAULT_PREFIX: usize = 2;
    const GUID_SEED: &str = "CAFEBABE";
    const GUID_POS: usize = 10;
    let mut hasher = Sha1::new();
    hasher.update(format!("{GUID_SEED}{apple_id}{GUID_SEED}").as_bytes());
    let h = hex::encode(hasher.finalize());
    let default_part = &DEFAULT_GUID[..GUID_DEFAULT_PREFIX];
    let hash_part = &h[GUID_POS..GUID_POS + (DEFAULT_GUID.len() - GUID_DEFAULT_PREFIX)];
    format!("{default_part}{hash_part}").to_uppercase()
}

/// POST va tu theo redirect 301/302/303/307/308 bang POST lai (Apple tra 302 sang pod khac;
/// reqwest mac dinh doi thanh GET nen body rong -> loi "UnexpectedEof").
async fn post_follow_redirects(
    client: &Client,
    mut url: String,
    headers: HeaderMap,
    body: String,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut hops = 0;
    loop {
        let resp = client
            .post(&url)
            .headers(headers.clone())
            .body(body.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .await?;
        if resp.status().is_redirection() && hops < 5 {
            if let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                if let Ok(base) = reqwest::Url::parse(&url) {
                    if let Ok(next) = base.join(loc) {
                        url = next.to_string();
                        hops += 1;
                        continue;
                    }
                }
            }
        }
        return Ok(resp);
    }
}

/// Apple yeu cau body dang plist XML (khong phai JSON).
fn json_to_plist_xml(v: &serde_json::Value) -> String {
    let mut d = Dictionary::new();
    if let Some(m) = v.as_object() {
        for (k, val) in m {
            let sv = match val {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            d.insert(k.clone(), Value::String(sv));
        }
    }
    let mut buf = Vec::new();
    let _ = Value::Dictionary(d).to_writer_xml(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn plist_from_bytes(bytes: &[u8]) -> Result<Dictionary, String> {
    let start = bytes.windows(6).position(|w| w == b"<plist").unwrap_or(0);
    let slice = if start > 0 { &bytes[start..] } else { bytes };
    // Apple co the tra ve them du lieu dinh sau tag dong </plist> (vi du nhieu
    // plist ghep lien nhau trong cung 1 response loi). Cat dung den het </plist>
    // dau tien de tranh "ExpectedEndOfEventStream" khi parser gap them du lieu
    // sau khi da doc xong 1 document hoan chinh.
    const CLOSE_TAG: &[u8] = b"</plist>";
    let slice = match slice
        .windows(CLOSE_TAG.len())
        .position(|w| w == CLOSE_TAG)
    {
        Some(end) => &slice[..end + CLOSE_TAG.len()],
        None => slice,
    };
    let value = match Value::from_reader(Cursor::new(slice)) {
        Ok(v) => v,
        Err(first_err) => {
            // Fallback: lay dict goc dau tien (can bang <dict>/</dict>) va parse rieng.
            let text = String::from_utf8_lossy(slice);
            match first_root_dict(&text).and_then(|d| {
                let wrapped = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{d}</plist>");
                Value::from_reader(Cursor::new(wrapped.into_bytes())).ok()
            }) {
                Some(v) => v,
                None => {
                    let snippet: String = text.chars().take(300).collect();
                    return Err(format!(
                        "Khong the giai ma phan hoi tu Apple: {first_err} | noi dung: {snippet}"
                    ));
                }
            }
        }
    };
    match value {
        Value::Dictionary(d) => Ok(d),
        other => Err(format!("Phan hoi Apple khong phai dictionary: {other:?}")),
    }
}

/// Tra ve chuoi `<dict>...</dict>` goc dau tien (dem long nhau).
fn first_root_dict(text: &str) -> Option<String> {
    let start = text.find("<dict>")?;
    let mut depth = 0usize;
    let mut i = start;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("<dict>") {
            depth += 1;
            i += 6;
        } else if rest.starts_with("</dict>") {
            depth -= 1;
            i += 7;
            if depth == 0 {
                return Some(text[start..i].to_string());
            }
        } else {
            i += rest.chars().next()?.len_utf8();
        }
    }
    None
}

fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Integer(i) => i
            .as_signed()
            .map(|n| n.to_string())
            .or_else(|| i.as_unsigned().map(|n| n.to_string())),
        Value::Boolean(b) => Some(b.to_string()),
        Value::Real(r) => Some(r.to_string()),
        _ => None,
    }
}

fn dict_string(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key).and_then(value_as_string)
}

pub fn classify_login_plist(resp: &Dictionary) -> AuthOutcome {
    let ds_person_id = dict_string(resp, "dsPersonId");
    let password_token = dict_string(resp, "passwordToken");
    if ds_person_id.filter(|s| !s.is_empty()).is_some()
        && password_token.filter(|s| !s.is_empty()).is_some()
    {
        let account_name = resp
            .get("accountInfo")
            .and_then(|v| v.as_dictionary())
            .and_then(|info| info.get("address"))
            .and_then(|v| v.as_dictionary())
            .map(|addr| {
                let first = dict_string(addr, "firstName").unwrap_or_default();
                let last = dict_string(addr, "lastName").unwrap_or_default();
                format!("{first} {last}").trim().to_string()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        return AuthOutcome::Success { account_name };
    }
    let customer_message = dict_string(resp, "customerMessage")
        .unwrap_or_else(|| "Thong tin dang nhap khong chinh xac".to_string());
    let low = customer_message.to_lowercase();
    let wrong_pw = [
        "incorrect",
        "khong chinh xac",
        "wrong",
        "invalid",
        "disabled",
        "locked",
        "không chính xác",
    ]
    .iter()
    .any(|k| low.contains(k));
    let needs_code = [
        "verification",
        "verify",
        "two-factor",
        "badlogin.configurator",
        "ma xac",
        "mã xác",
    ]
    .iter()
    .any(|k| low.contains(k));
    if needs_code && !wrong_pw {
        AuthOutcome::Requires2Fa
    } else {
        AuthOutcome::Failed(customer_message)
    }
}

pub fn format_version_entries(
    version_ids_newest_first: &[String],
    labels_for_top: &[String],
) -> Vec<VersionEntry> {
    version_ids_newest_first
        .iter()
        .enumerate()
        .map(|(i, v_id)| {
            let lab = labels_for_top.get(i).cloned().unwrap_or_default();
            let version = if lab.is_empty() {
                format!("Build {v_id}")
            } else {
                format!("{lab} (Build {v_id})")
            };
            VersionEntry {
                id: v_id.clone(),
                version,
            }
        })
        .collect()
}

impl IpaTool {
    pub fn new(apple_id: String, password: String) -> Result<Self, String> {
        let guid = generate_guid(&apple_id);
        let client = Client::builder()
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            apple_id,
            password,
            guid,
            client,
            pod: None,
            storefront: DEFAULT_STOREFRONT.to_string(),
            auth_headers: HeaderMap::new(),
            account_name: String::new(),
            is_authenticated: false,
        })
    }

    pub fn is_authenticated(&self) -> bool {
        self.is_authenticated
    }

    fn configurator_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(USER_AGENT, HeaderValue::from_static(USER_AGENT_CFG));
        h
    }

    async fn get_bag_endpoint(&self) -> String {
        // Endpoint bag cu (buy.itunes.../authenticate) nay tra 204 rong; dung endpoint native/fast.
        if true {
            return AUTH_FALLBACK.to_string();
        }
        let url = format!("https://init.itunes.apple.com/bag.xml?guid={}", self.guid);
        let mut headers = Self::configurator_headers();
        headers.insert("Accept", HeaderValue::from_static("application/xml"));
        let Ok(resp) = Client::new()
            .get(url)
            .headers(headers)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        else {
            return AUTH_FALLBACK.to_string();
        };
        if !resp.status().is_success() {
            return AUTH_FALLBACK.to_string();
        }
        let Ok(bytes) = resp.bytes().await else {
            return AUTH_FALLBACK.to_string();
        };
        let Ok(dict) = plist_from_bytes(&bytes) else {
            return AUTH_FALLBACK.to_string();
        };
        let Some(endpoint) = dict
            .get("urlBag")
            .and_then(|v| v.as_dictionary())
            .and_then(|bag| dict_string(bag, "authenticateAccount"))
        else {
            return AUTH_FALLBACK.to_string();
        };
        // Khong them dau '/' o cuoi: Apple tra 404 cho .../authenticate/
        endpoint.trim_end_matches('/').to_string()
    }

    fn apply_response_headers(&mut self, headers: &HeaderMap) {
        if let Some(pod) = headers.get("pod").and_then(|v| v.to_str().ok()) {
            self.pod = Some(pod.to_string());
        }
        if let Some(sf) = headers
            .get("x-set-apple-store-front")
            .and_then(|v| v.to_str().ok())
        {
            self.storefront = sf.to_string();
        }
    }

    pub async fn authenticate(&mut self, code: Option<&str>) -> AuthOutcome {
        let mut final_password = self.password.clone();
        if let Some(code) = code.filter(|c| !c.is_empty()) {
            final_password.push_str(code);
        }
        let auth_url = self.get_bag_endpoint().await;
        let mut last_error = "Dang nhap that bai".to_string();
        for attempt in 1..=4 {
            let payload = serde_json::json!({
                "appleId": self.apple_id,
                "password": final_password,
                "guid": self.guid,
                "rmp": "0",
                "why": "signIn",
                "attempt": attempt.to_string(),
                "createSession": "true",
            });
            let compact = json_to_plist_xml(&payload);
            let mut headers = Self::configurator_headers();
            headers.insert("Accept", HeaderValue::from_static("*/*"));
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
            let send = |url: String, headers: HeaderMap, body: String, client: Client| async move {
                post_follow_redirects(&client, url, headers, body).await
            };
            let resp = match send(
                auth_url.clone(),
                headers.clone(),
                compact.clone(),
                self.client.clone(),
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_error = e.to_string();
                    continue;
                }
            };
            self.apply_response_headers(resp.headers());
            let mut bytes = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    last_error = e.to_string();
                    continue;
                }
            };
            if bytes.is_empty() {
                let fallback_url = format!("{}/fast/", auth_url.trim_end_matches('/'));
                match send(fallback_url, headers, compact, self.client.clone()).await {
                    Ok(r2) => {
                        self.apply_response_headers(r2.headers());
                        bytes = match r2.bytes().await {
                            Ok(b) => b,
                            Err(e) => {
                                last_error = e.to_string();
                                continue;
                            }
                        };
                    }
                    Err(e) => {
                        last_error = e.to_string();
                        continue;
                    }
                }
            }
            if bytes.is_empty() {
                last_error = "Apple tra ve phan hoi rong khi dang nhap".to_string();
                continue;
            }
            let dict = match plist_from_bytes(&bytes) {
                Ok(d) => d,
                Err(e) => return AuthOutcome::Failed(e),
            };
            match classify_login_plist(&dict) {
                AuthOutcome::Success { account_name } => {
                    let ds_person_id = dict_string(&dict, "dsPersonId").unwrap_or_default();
                    let password_token = dict_string(&dict, "passwordToken").unwrap_or_default();
                    let dsid = dict
                        .get("download-queue-info")
                        .and_then(|v| v.as_dictionary())
                        .and_then(|q| dict_string(q, "dsid"))
                        .unwrap_or_else(|| ds_person_id.clone());
                    let mut auth_headers = HeaderMap::new();
                    if let Ok(v) = HeaderValue::from_str(&dsid) {
                        auth_headers.insert("X-Dsid", v.clone());
                        auth_headers.insert("iCloud-Dsid", v);
                    }
                    if let Ok(v) = HeaderValue::from_str(&self.storefront) {
                        auth_headers.insert("X-Apple-Store-Front", v);
                    }
                    if let Ok(v) = HeaderValue::from_str(&password_token) {
                        auth_headers.insert("X-Token", v);
                    }
                    self.auth_headers = auth_headers;
                    self.account_name = if account_name.is_empty() {
                        self.apple_id.clone()
                    } else {
                        account_name.clone()
                    };
                    self.is_authenticated = true;
                    return AuthOutcome::Success {
                        account_name: self.account_name.clone(),
                    };
                }
                AuthOutcome::Requires2Fa => {
                    if code.filter(|c| !c.is_empty()).is_none() {
                        return AuthOutcome::Requires2Fa;
                    }
                    last_error = dict_string(&dict, "customerMessage")
                        .unwrap_or_else(|| "Yeu cau ma 2FA".to_string());
                }
                AuthOutcome::Failed(msg) => return AuthOutcome::Failed(msg),
            }
        }
        AuthOutcome::Failed(last_error)
    }

    fn buy_url(&self) -> Result<String, String> {
        let pod = self
            .pod
            .as_ref()
            .ok_or_else(|| "Chua dang nhap hoac thieu thong tin Pod".to_string())?;
        Ok(format!(
            "https://p{pod}-buy.itunes.apple.com/WebObjects/MZFinance.woa/wa/volumeStoreDownloadProduct?guid={}",
            self.guid
        ))
    }

    async fn volume_store_post(&self, extra: BTreeMap<&str, String>) -> Result<Dictionary, String> {
        if !self.is_authenticated {
            return Err("Chua dang nhap hoac thieu thong tin Pod".into());
        }
        let url = self.buy_url()?;
        let mut payload = serde_json::json!({
            "creditDisplay": "",
            "guid": self.guid,
        });
        for (k, v) in extra {
            payload[k] = serde_json::Value::String(v);
        }
        let body = json_to_plist_xml(&payload);
        let mut headers = Self::configurator_headers();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        for (k, v) in self.auth_headers.iter() {
            headers.insert(k, v.clone());
        }
        let resp = post_follow_redirects(&self.client, url, headers, body)
            .await
            .map_err(|e| e.to_string())?;
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            return Err("Apple tra ve phan hoi rong (co the sai Pod/het phien dang nhap, hay dang nhap lai)".into());
        }
        plist_from_bytes(&bytes)
    }

    pub async fn get_version_ids(&self, app_id: &str) -> Result<Vec<String>, String> {
        let mut extra = BTreeMap::new();
        extra.insert("salableAdamId", app_id.to_string());
        let resp = self
            .volume_store_post(extra)
            .await
            .map_err(|e| format!("Loi lay phien ban ung dung: {e}"))?;
        if resp.contains_key("cancel-purchase-batch") {
            let error_msg = dict_string(&resp, "customerMessage")
                .unwrap_or_else(|| "Khong the lay thong tin ung dung.".into());
            return Err(format!("Loi lay phien ban ung dung: {error_msg}"));
        }
        let song_list = resp
            .get("songList")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if song_list.is_empty() {
            return Err("Loi lay phien ban ung dung: Khong tim thay thong tin ung dung.".into());
        }
        let metadata = song_list[0]
            .as_dictionary()
            .and_then(|d| d.get("metadata"))
            .and_then(|v| v.as_dictionary());
        let ids = metadata
            .and_then(|m| m.get("softwareVersionExternalIdentifiers"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(ids.iter().filter_map(value_as_string).collect())
    }

    pub async fn get_version_label(&self, app_id: &str, version_id: &str) -> String {
        let mut extra = BTreeMap::new();
        extra.insert("salableAdamId", app_id.to_string());
        extra.insert("externalVersionId", version_id.to_string());
        let Ok(resp) = self.volume_store_post(extra).await else {
            return String::new();
        };
        resp.get("songList")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_dictionary())
            .and_then(|d| d.get("metadata"))
            .and_then(|v| v.as_dictionary())
            .and_then(|md| {
                dict_string(md, "bundleShortVersionString")
                    .or_else(|| dict_string(md, "bundleVersion"))
            })
            .unwrap_or_default()
    }

    pub async fn lookup_versions(&self, app_id: &str) -> Result<Vec<VersionEntry>, String> {
        let mut ver_ids = self.get_version_ids(app_id).await?;
        ver_ids.reverse();
        let top: Vec<String> = ver_ids.iter().take(25).cloned().collect();
        let mut labels = Vec::with_capacity(top.len());
        for v in &top {
            labels.push(self.get_version_label(app_id, v).await);
        }
        Ok(format_version_entries(&ver_ids, &labels))
    }

    pub async fn download_ipa(
        &self,
        app_id: &str,
        version_id: &str,
        output_ipa_path: &Path,
    ) -> Result<(), String> {
        let mut extra = BTreeMap::new();
        extra.insert("salableAdamId", app_id.to_string());
        extra.insert("externalVersionId", version_id.to_string());
        let resp = self.volume_store_post(extra).await?;
        if resp.contains_key("cancel-purchase-batch") {
            let error_msg = dict_string(&resp, "customerMessage")
                .unwrap_or_else(|| "Khong the tai ung dung.".into());
            return Err(error_msg);
        }
        let song = resp
            .get("songList")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_dictionary())
            .ok_or_else(|| "Khong tim thay thong tin tai xuong ung dung.".to_string())?;
        let download_url = dict_string(song, "URL")
            .ok_or_else(|| "Khong co URL tai xuong tu may chu Apple.".to_string())?;
        let sinfs = song
            .get("sinfs")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut metadata = song
            .get("metadata")
            .and_then(|v| v.as_dictionary())
            .cloned()
            .unwrap_or_default();
        metadata.insert("apple-id".into(), Value::String(self.apple_id.clone()));
        metadata.insert("userName".into(), Value::String(self.apple_id.clone()));

        let temp_zip_path = PathBuf::from(format!("{}.tmp", output_ipa_path.display()));
        let temp_extract_dir = PathBuf::from(format!("{}_extracted", temp_zip_path.display()));
        let result = self
            .download_and_sign(
                &download_url,
                &sinfs,
                &metadata,
                output_ipa_path,
                &temp_zip_path,
                &temp_extract_dir,
            )
            .await;
        let _ = fs::remove_file(&temp_zip_path);
        let _ = fs::remove_dir_all(&temp_extract_dir);
        result
    }

    async fn download_and_sign(
        &self,
        download_url: &str,
        sinfs: &[Value],
        metadata: &Dictionary,
        output_ipa_path: &Path,
        temp_zip_path: &Path,
        temp_extract_dir: &Path,
    ) -> Result<(), String> {
        let bytes = Client::new()
            .get(download_url)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .bytes()
            .await
            .map_err(|e| e.to_string())?;
        if let Some(parent) = temp_zip_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(temp_zip_path, &bytes).map_err(|e| e.to_string())?;
        if temp_extract_dir.exists() {
            fs::remove_dir_all(temp_extract_dir).map_err(|e| e.to_string())?;
        }
        fs::create_dir_all(temp_extract_dir).map_err(|e| e.to_string())?;
        {
            let file = fs::File::open(temp_zip_path).map_err(|e| e.to_string())?;
            let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;
            archive.extract(temp_extract_dir).map_err(|e| e.to_string())?;
        }
        let metadata_path = temp_extract_dir.join("iTunesMetadata.plist");
        plist::to_file_xml(&metadata_path, metadata).map_err(|e| e.to_string())?;
        let payload_dir = temp_extract_dir.join("Payload");
        if !payload_dir.exists() {
            return Err("Khong tim thay thu muc Payload trong file tai ve".into());
        }
        let app_folder = fs::read_dir(&payload_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().ends_with(".app"))
            .ok_or_else(|| "Khong tim thay file thuc thi .app".to_string())?;
        let app_content_dir = app_folder.path();
        let sc_info_dir = app_content_dir.join("SC_Info");
        let manifest_path = sc_info_dir.join("Manifest.plist");
        if manifest_path.exists() {
            let sc_manifest: Dictionary =
                plist::from_file(&manifest_path).map_err(|e| e.to_string())?;
            let sinf_paths = sc_manifest
                .get("SinfPaths")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for (i, sinf_path) in sinf_paths.iter().enumerate() {
                let rel = value_as_string(sinf_path).unwrap_or_default().replace('\\', "/");
                let target = app_content_dir.join(&rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let data = sinfs
                    .get(i)
                    .and_then(|v| v.as_dictionary())
                    .and_then(|d| d.get("sinf"))
                    .and_then(|v| match v {
                        Value::Data(b) => Some(b.clone()),
                        _ => None,
                    })
                    .ok_or_else(|| "Thieu du lieu chu ky SINF".to_string())?;
                fs::write(target, data).map_err(|e| e.to_string())?;
            }
        } else {
            let info_list: Dictionary =
                plist::from_file(app_content_dir.join("Info.plist")).map_err(|e| e.to_string())?;
            let executable_name = dict_string(&info_list, "CFBundleExecutable")
                .ok_or_else(|| "Khong tim thay truong CFBundleExecutable trong Info.plist".to_string())?;
            let target = sc_info_dir.join(format!("{executable_name}.sinf"));
            fs::create_dir_all(&sc_info_dir).map_err(|e| e.to_string())?;
            let data = sinfs
                .first()
                .and_then(|v| v.as_dictionary())
                .and_then(|d| d.get("sinf"))
                .and_then(|v| match v {
                    Value::Data(b) => Some(b.clone()),
                    _ => None,
                })
                .ok_or_else(|| "Thieu du lieu chu ky SINF".to_string())?;
            fs::write(target, data).map_err(|e| e.to_string())?;
        }
        if output_ipa_path.exists() {
            fs::remove_file(output_ipa_path).map_err(|e| e.to_string())?;
        }
        if let Some(parent) = output_ipa_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        zip_dir(temp_extract_dir, output_ipa_path)
    }
}

fn zip_dir(src: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    fn add(
        zip: &mut zip::ZipWriter<fs::File>,
        src: &Path,
        dir: &Path,
        options: SimpleFileOptions,
    ) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let rel = path.strip_prefix(src).map_err(|e| e.to_string())?;
            let name = rel.to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                zip.add_directory(format!("{name}/"), options)
                    .map_err(|e| e.to_string())?;
                add(zip, src, &path, options)?;
            } else {
                zip.start_file(name, options).map_err(|e| e.to_string())?;
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                zip.write_all(&bytes).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    add(&mut zip, src, src, options)?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn get_app_details_from_itunes(app_id: &str) -> Result<AppDetails, String> {
    let url = format!("https://itunes.apple.com/lookup?id={app_id}&entity=software");
    let resp = reqwest::get(url).await.map_err(|e| e.to_string())?;
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let item = data
        .get("results")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| "Khong the truy van thong tin ung dung tu iTunes.".to_string())?;
    Ok(AppDetails {
        name: item
            .get("trackName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        artist: item
            .get("artistName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        icon: item
            .get("artworkUrl512")
            .or_else(|| item.get("artworkUrl100"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        bundle_id: item
            .get("bundleId")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        version: item
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict_from_xml(xml: &str) -> Dictionary {
        plist_from_bytes(xml.as_bytes()).expect("plist")
    }

    #[test]
    fn plist_from_bytes_falls_back_to_first_dict_when_extra_value_inside_plist() {
        let xml = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>a</key><string>b</string></dict><string>extra</string></plist>";
        let d = plist_from_bytes(xml.as_bytes()).expect("fallback");
        assert_eq!(dict_string(&d, "a"), Some("b".to_string()));
    }

    #[test]
    fn plist_from_bytes_ignores_trailing_garbage_after_close_tag() {
        // Mo phong truong hop Apple tra ve them du lieu dinh sau </plist>
        // (vi du ghep 2 plist lien nhau), truoc day gay loi
        // "ExpectedEndOfEventStream { found: String }".
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>customerMessage</key><string>ok</string>
</dict></plist>garbage-text-sau-close-tag"#;
        let dict = plist_from_bytes(xml.as_bytes()).expect("phai parse duoc, bo qua rac phia sau");
        assert_eq!(dict_string(&dict, "customerMessage"), Some("ok".to_string()));
    }

    #[test]
    fn extract_app_id_from_digits_and_store_url() {
        assert_eq!(extract_app_id("835599320"), "835599320");
        assert_eq!(
            extract_app_id("https://apps.apple.com/us/app/tiktok/id835599320?uo=4"),
            "835599320"
        );
        assert_eq!(extract_app_id("  id12345abc"), "12345");
        assert_eq!(extract_app_id("no-id-here"), "");
    }

    #[test]
    fn login_success_reads_tokens() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>dsPersonId</key><integer>42</integer>
<key>passwordToken</key><string>tok</string>
<key>accountInfo</key><dict><key>address</key><dict>
<key>firstName</key><string>Ann</string>
<key>lastName</key><string>Lee</string>
</dict></dict>
</dict></plist>"#;
        match classify_login_plist(&dict_from_xml(xml)) {
            AuthOutcome::Success { account_name } => assert_eq!(account_name, "Ann Lee"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn login_wrong_password_is_not_2fa() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>customerMessage</key><string>Your Apple ID or password was incorrect.</string>
</dict></plist>"#;
        match classify_login_plist(&dict_from_xml(xml)) {
            AuthOutcome::Failed(msg) => assert!(msg.to_lowercase().contains("incorrect")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn login_locked_is_not_2fa() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>customerMessage</key><string>This Apple ID has been locked for security reasons.</string>
</dict></plist>"#;
        match classify_login_plist(&dict_from_xml(xml)) {
            AuthOutcome::Failed(msg) => assert!(msg.to_lowercase().contains("locked")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn login_requires_verification_code() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>customerMessage</key><string>Enter the verification code sent to your devices.</string>
</dict></plist>"#;
        assert_eq!(
            classify_login_plist(&dict_from_xml(xml)),
            AuthOutcome::Requires2Fa
        );
    }

    #[test]
    fn version_labels_top_25_only() {
        let ids: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let mut labels = vec![String::new(); 25];
        labels[0] = "47.2.0".into();
        labels[1] = "47.1.0".into();
        let entries = format_version_entries(&ids, &labels);
        assert_eq!(entries.len(), 30);
        assert_eq!(entries[0].version, "47.2.0 (Build 0)");
        assert_eq!(entries[1].version, "47.1.0 (Build 1)");
        assert_eq!(entries[24].version, "Build 24");
        assert_eq!(entries[25].version, "Build 25");
        assert_eq!(entries[29].version, "Build 29");
    }

    #[tokio::test]
    #[ignore]
    async fn live_login_and_versions() {
        let id = std::env::var("IPA_ID").unwrap();
        let pw = std::env::var("IPA_PW").unwrap();
        let mut t = IpaTool::new(id, pw).unwrap();
        println!("AUTH_URL: {}", t.get_bag_endpoint().await);
        let r = t.authenticate(None).await;
        println!("AUTH: {:?}", match &r { AuthOutcome::Success{account_name} => format!("OK {account_name}"), AuthOutcome::Requires2Fa => "2FA".into(), AuthOutcome::Failed(m) => format!("FAIL {m}") });
        if matches!(r, AuthOutcome::Success{..}) {
            let v = t.get_version_ids("310633997").await;
            println!("VERSIONS: {:?}", v.map(|x| x.len()));
        }
    }

    #[tokio::test]
    async fn itunes_lookup_tiktok_live() {
        let details = get_app_details_from_itunes("835599320")
            .await
            .expect("itunes lookup");
        assert!(
            details.name.to_lowercase().contains("tiktok"),
            "name={}",
            details.name
        );
        assert_eq!(details.bundle_id, "com.zhiliaoapp.musically");
    }
}
