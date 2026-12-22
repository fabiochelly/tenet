//! A small S3 client: requests signed here (SigV4), one pool of kept-alive connections, retries,
//! and a listing that reads a branch in parallel. Speaks to AWS and to what copies it (Scaleway,
//! OVH, R2, MinIO, Ceph…). The transfers are in `s3_transfer`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::{Method, StatusCode};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::config::S3Account;

/// Pages of a listing asked for at the same time.
const LIST_PARALLEL: usize = 48;
/// Tries of a request before its error is told.
pub(crate) const TRIES: u32 = 5;
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
/// The longest life SigV4 gives a signed link: seven days.
pub const MAX_LINK_SECS: u64 = 7 * 86_400;

/// The threads of the S3 work, started with the first storage opened: a big transfer never slows
/// the databases down.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        tokio::runtime::Builder::new_multi_thread().worker_threads(n).enable_all().thread_name("tenet-s3").build().expect("runtime tokio")
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    /// The whole key; a "folder" ends with `/`.
    pub key: String,
    pub size: u64,
    /// Seconds since 1970, 0 for a folder.
    pub modified: i64,
    pub etag: String,
    /// A common prefix, not an object.
    pub prefix: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl Error {
    pub(crate) fn local(message: impl Into<String>) -> Self {
        Self { status: 0, code: String::new(), message: message.into() }
    }

    /// Worth another try: the network, or a server that is overloaded.
    pub(crate) fn passing(&self) -> bool {
        self.code == "network" || self.status == 429 || self.status >= 500 && self.status != 501 || matches!(self.code.as_str(), "SlowDown" | "RequestTimeout" | "InternalError")
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let known = match self.code.as_str() {
            "InvalidAccessKeyId" => "clé d'accès inconnue de ce serveur",
            "SignatureDoesNotMatch" => "clé secrète refusée",
            "AccessDenied" | "AllAccessDisabled" => "accès refusé : cette clé n'a pas ce droit",
            "NoSuchBucket" => "ce bucket n'existe pas",
            "NoSuchKey" => "cet objet n'existe plus",
            "RequestTimeTooSkewed" => "l'horloge de cette machine n'est pas à l'heure",
            "AccessControlListNotSupported" => "ce bucket refuse les droits par objet (ACL désactivées) : la visibilité s'y règle par la politique du bucket",
            "InvalidObjectState" => "objet archivé (Glacier) : à restaurer avant de le lire",
            "PreconditionFailed" => "l'objet a changé pendant la lecture",
            _ => "",
        };
        if !known.is_empty() {
            return f.write_str(known);
        }
        match (self.status, self.code.as_str(), self.message.as_str()) {
            (0, _, m) => f.write_str(m),
            (403, "", _) => f.write_str("accès refusé (403)"),
            (404, "", _) => f.write_str("introuvable (404)"),
            (s, "", "") => write!(f, "erreur HTTP {s}"),
            (s, "", m) => write!(f, "HTTP {s} : {m}"),
            (_, c, m) => write!(f, "{c} : {m}"),
        }
    }
}

impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.to_string()
    }
}

pub type Res<T> = Result<T, Error>;

struct Inner {
    http: reqwest::Client,
    scheme: String,
    /// Host and port. AWS: per region, see `host`.
    host: String,
    aws: bool,
    region: String,
    access_key: String,
    secret: String,
    virtual_host: bool,
    /// The region of the buckets that said they were elsewhere.
    regions: Mutex<HashMap<String, String>>,
    /// The signing key of a day and a region: four HMACs saved per request.
    keys: Mutex<HashMap<String, [u8; 32]>>,
}

#[derive(Clone)]
pub struct Client(Arc<Inner>);

/// One request, kept whole so that it can be signed and sent again.
pub(crate) struct Request<'a> {
    pub method: Method,
    pub bucket: &'a str,
    pub key: &'a str,
    pub query: Vec<(&'a str, String)>,
    /// Lower-case names; all signed.
    pub headers: Vec<(&'static str, String)>,
    pub body: Bytes,
}

impl<'a> Request<'a> {
    pub fn new(method: Method, bucket: &'a str, key: &'a str) -> Self {
        Self { method, bucket, key, query: Vec::new(), headers: Vec::new(), body: Bytes::new() }
    }
    pub fn query(mut self, k: &'a str, v: impl Into<String>) -> Self {
        self.query.push((k, v.into()));
        self
    }
    pub fn header(mut self, k: &'static str, v: impl Into<String>) -> Self {
        self.headers.push((k, v.into()));
        self
    }
    pub fn body(mut self, b: impl Into<Bytes>) -> Self {
        self.body = b.into();
        self
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().into()
}

/// Percent-encoding as SigV4 wants it; `/` kept in a path.
fn encode(s: &str, slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len() + 8);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') || slash && b == b'/' {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let two = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], two) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
                continue;
            }
            (b'+', _) => out.push(b' '),
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn canonical_query(query: &[(&str, String)]) -> String {
    let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (encode(k, false), encode(v, false))).collect();
    q.sort();
    q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

/// `(20261222, 20261222T101500Z)`.
fn stamp(t: SystemTime) -> (String, String) {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    let day = format!("{y:04}{m:02}{d:02}");
    let full = format!("{day}T{:02}{:02}{:02}Z", s / 3600, s / 60 % 60, s % 60);
    (day, full)
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

/// `2026-12-22T10:15:00.000Z` to seconds since 1970; 0 when unreadable.
fn parse_date(s: &str) -> i64 {
    let n = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(m), Some(d), Some(h), Some(mi), Some(sec)) = (n(0..4), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19)) else { return 0 };
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    days * 86_400 + h * 3600 + mi * 60 + sec
}

/// `2026-12-22 10:15`, `offset` seconds east of UTC.
pub fn show_date(secs: i64, offset: i64) -> String {
    let t = secs + offset;
    let (y, m, d) = civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s / 60 % 60)
}

/// Reads an XML answer: `leaf(parent, name, text)` for each element without children,
/// `close(name)` at the end of the others.
fn xml(text: &str, mut leaf: impl FnMut(&str, &str, &str), mut close: impl FnMut(&str)) -> Res<()> {
    let bad = |e: String| Error::local(format!("réponse illisible du serveur : {e}"));
    let mut reader = Reader::from_str(text);
    let mut stack: Vec<String> = Vec::new();
    let mut value = String::new();
    let mut is_leaf = false;
    loop {
        match reader.read_event().map_err(|e| bad(e.to_string()))? {
            Event::Start(e) => {
                let name = e.name();
                let name: &str = name.as_ref();
                stack.push(name.rsplit(':').next().unwrap_or(name).to_string());
                value.clear();
                is_leaf = true;
            }
            Event::Empty(e) => {
                let name = e.name();
                let name: &str = name.as_ref();
                leaf(stack.last().map_or("", |s| s), name, "");
                is_leaf = false;
            }
            Event::Text(t) => value.push_str(&t),
            Event::CData(t) => value.push_str(&t),
            Event::GeneralRef(r) => {
                let name: &str = &r;
                match name {
                    "amp" => value.push('&'),
                    "lt" => value.push('<'),
                    "gt" => value.push('>'),
                    "quot" => value.push('"'),
                    "apos" => value.push('\''),
                    n => {
                        let code = n.strip_prefix("#x").map(|h| u32::from_str_radix(h, 16).ok()).unwrap_or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()));
                        value.extend(code.and_then(char::from_u32));
                    }
                }
            }
            Event::End(_) => {
                let name = stack.pop().unwrap_or_default();
                if std::mem::take(&mut is_leaf) {
                    leaf(stack.last().map_or("", |s| s), &name, &value);
                } else {
                    close(&name);
                }
            }
            Event::Eof => return if stack.is_empty() { Ok(()) } else { Err(bad("coupée".into())) },
            _ => {}
        }
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            c => out.push(c),
        }
    }
    out
}

fn error_of(status: u16, body: &str) -> Error {
    let mut e = Error { status, code: String::new(), message: String::new() };
    let _ = xml(
        body,
        |parent, name, v| match (parent, name) {
            ("Error", "Code") => e.code = v.to_string(),
            ("Error", "Message") => e.message = v.to_string(),
            _ => {}
        },
        |_| {},
    );
    e
}

#[derive(Debug, Default)]
struct ListPage {
    entries: Vec<Object>,
    next: Option<String>,
}

fn parse_list(text: &str) -> Res<ListPage> {
    let mut page = ListPage::default();
    let blank = || Object { key: String::new(), size: 0, modified: 0, etag: String::new(), prefix: false };
    let entries = std::cell::RefCell::new((Vec::with_capacity(1000), blank()));
    let (mut truncated, mut url, mut next) = (false, false, None);
    xml(
        text,
        |parent, name, v| {
            let mut e = entries.borrow_mut();
            match (parent, name) {
                ("Contents", "Key") => e.1.key = v.to_string(),
                ("Contents", "Size") => e.1.size = v.trim().parse().unwrap_or(0),
                ("Contents", "LastModified") => e.1.modified = parse_date(v.trim()),
                ("Contents", "ETag") => e.1.etag = v.trim_matches('"').to_string(),
                ("CommonPrefixes", "Prefix") => {
                    let p = Object { key: v.to_string(), prefix: true, ..blank() };
                    e.0.push(p);
                }
                ("ListBucketResult", "IsTruncated") => truncated = v.trim() == "true",
                ("ListBucketResult", "EncodingType") => url = v.trim() == "url",
                ("ListBucketResult", "NextContinuationToken") => next = Some(v.to_string()),
                _ => {}
            }
        },
        |name| {
            if name == "Contents" {
                let mut e = entries.borrow_mut();
                let o = std::mem::replace(&mut e.1, blank());
                e.0.push(o);
            }
        },
    )?;
    page.entries = entries.into_inner().0;
    if url {
        for o in &mut page.entries {
            if o.key.contains(['%', '+']) {
                o.key = decode(&o.key);
            }
        }
    }
    // Objects and prefixes come in two lists: one order.
    page.entries.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    if truncated {
        page.next = Some(next.ok_or_else(|| Error::local("le serveur annonce une suite à la liste sans dire où la reprendre"))?);
    }
    Ok(page)
}

/// Keys `lo < key ≤ hi` still to be listed.
#[derive(Debug)]
struct Range {
    lo: String,
    hi: Option<String>,
    token: Option<String>,
    pages: u32,
}

/// Where the rest of a range can be cut, after a page that went from `first` to `last`: at the
/// first letter that differs between the two, every letter or digit still to come; then the same
/// at the start of each folder name above (the first ones, from `base` letters on).
fn cuts(base: usize, first: &str, last: &str, hi: Option<&str>) -> Vec<String> {
    let mut at = first.bytes().zip(last.bytes()).take_while(|(a, b)| a == b).count();
    while !last.is_char_boundary(at) {
        at -= 1;
    }
    let above = std::iter::once(base).chain(last.bytes().enumerate().filter(|(i, b)| *b == b'/' && *i >= base).map(|(i, _)| i + 1)).take_while(|p| *p < at).take(2);
    let mut places: Vec<usize> = above.chain([at]).collect();
    // Deepest first: the keys come out in order.
    places.reverse();
    let mut out = Vec::new();
    for at in places {
        let Some(&c) = last.as_bytes().get(at) else { continue };
        let letters = (b'0'..=b'9').chain(b'A'..=b'Z').chain(b'a'..=b'z').filter(|x| *x > c);
        out.extend(letters.map(|x| format!("{}{}", &last[..at], x as char)).filter(|k| hi.is_none_or(|h| k.as_str() < h)));
    }
    out
}

impl Client {
    pub fn new(a: &S3Account, secret: String) -> Result<Self, String> {
        let region = Some(a.region.trim()).filter(|r| !r.is_empty()).unwrap_or("us-east-1").to_string();
        let endpoint = a.endpoint.trim().trim_end_matches('/');
        let aws = endpoint.is_empty() || endpoint.ends_with(".amazonaws.com");
        let (scheme, host) = match endpoint.split_once("://") {
            _ if endpoint.is_empty() => ("https", format!("s3.{region}.amazonaws.com")),
            Some((s @ ("http" | "https"), h)) => (s, h.to_string()),
            Some((s, _)) => return Err(format!("Adresse invalide : « {s}:// » n'est ni http ni https")),
            None => ("https", endpoint.to_string()),
        };
        if host.contains('/') {
            return Err("Adresse invalide : seulement le serveur, sans chemin (le bucket a son champ)".into());
        }
        // As signed: a default port is never sent in Host.
        let host = host.strip_suffix(if scheme == "https" { ":443" } else { ":80" }).unwrap_or(&host).to_lowercase();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(128)
            // A redirection would carry a signature made for another host.
            .redirect(reqwest::redirect::Policy::none())
            // One connection per transfer: over HTTP/2 they would all share a single one.
            .http1_only()
            .build()
            .map_err(|e| format!("Client HTTP : {e}"))?;
        Ok(Self(Arc::new(Inner {
            http,
            scheme: scheme.into(),
            host,
            aws,
            region,
            access_key: a.access_key.trim().to_string(),
            secret: secret.trim().to_string(),
            virtual_host: a.virtual_host,
            regions: Mutex::default(),
            keys: Mutex::default(),
        })))
    }

    fn region_of(&self, bucket: &str) -> String {
        self.0.regions.lock().ok().and_then(|r| r.get(bucket).cloned()).unwrap_or_else(|| self.0.region.clone())
    }

    /// Host and encoded path of an object.
    fn address(&self, bucket: &str, key: &str, region: &str) -> (String, String) {
        let i = &self.0;
        let host = if i.aws && region != i.region { format!("s3.{region}.amazonaws.com") } else { i.host.clone() };
        let key = encode(key, true);
        match (bucket.is_empty(), i.virtual_host) {
            (true, _) => (host, "/".into()),
            (false, true) => (format!("{bucket}.{host}"), format!("/{key}")),
            (false, false) => (host, format!("/{}/{key}", encode(bucket, false)).trim_end_matches(if key.is_empty() { "/" } else { "\0" }).to_string()),
        }
    }

    fn sign(&self, day: &str, full: &str, region: &str, canonical: &str) -> String {
        let id = format!("{day}/{region}");
        let known = self.0.keys.lock().ok().and_then(|k| k.get(&id).copied());
        let key = known.unwrap_or_else(|| {
            let k = hmac(format!("AWS4{}", self.0.secret).as_bytes(), day);
            let k = hmac(&hmac(&hmac(&k, region), "s3"), "aws4_request");
            if let Ok(mut keys) = self.0.keys.lock() {
                keys.insert(id, k);
            }
            k
        });
        let text = format!("AWS4-HMAC-SHA256\n{full}\n{day}/{region}/s3/aws4_request\n{}", hex(&Sha256::digest(canonical.as_bytes())));
        hex(&hmac(&key, &text))
    }

    /// Signs and sends, once.
    async fn send_once(&self, r: &Request<'_>) -> Res<reqwest::Response> {
        let region = self.region_of(r.bucket);
        let (host, path) = self.address(r.bucket, r.key, &region);
        let query = canonical_query(&r.query);
        let (day, full) = stamp(SystemTime::now());
        // Small XML bodies are hashed; files are not (TLS already guards them, and hashing
        // would cost more than sending).
        let hash = if r.body.len() < 1 << 20 { hex(&Sha256::digest(&r.body)) } else { UNSIGNED.to_string() };
        let mut headers: Vec<(&str, &str)> = vec![("host", &host), ("x-amz-content-sha256", &hash), ("x-amz-date", &full)];
        headers.extend(r.headers.iter().map(|(k, v)| (*k, v.as_str())));
        headers.sort_unstable();
        let names = headers.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
        let lines: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
        let canonical = format!("{}\n{path}\n{query}\n{lines}\n{names}\n{hash}", r.method);
        let signature = self.sign(&day, &full, &region, &canonical);
        let url = format!("{}://{host}{path}{}{query}", self.0.scheme, if query.is_empty() { "" } else { "?" });
        let mut req = self.0.http.request(r.method.clone(), url);
        for (k, v) in headers.iter().filter(|h| h.0 != "host") {
            req = req.header(*k, *v);
        }
        req = req.header("authorization", format!("AWS4-HMAC-SHA256 Credential={}/{day}/{region}/s3/aws4_request, SignedHeaders={names}, Signature={signature}", self.0.access_key));
        if !r.body.is_empty() || matches!(r.method, Method::PUT | Method::POST) {
            req = req.header("content-length", r.body.len()).body(r.body.clone());
        }
        let resp = req.send().await.map_err(network)?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let elsewhere = resp.headers().get("x-amz-bucket-region").and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = resp.text().await.unwrap_or_default();
        let mut e = error_of(status.as_u16(), &body);
        if let Some(there) = elsewhere
            && there != region
            && !r.bucket.is_empty()
        {
            if let Ok(mut regions) = self.0.regions.lock() {
                regions.insert(r.bucket.to_string(), there);
            }
            e.code = "elsewhere".into();
        }
        Err(e)
    }

    /// Sends, again after a passing failure (0.2 s, then twice as long each time).
    pub(crate) async fn send(&self, r: Request<'_>) -> Res<reqwest::Response> {
        let mut tries = 0;
        let mut moved = false;
        loop {
            match self.send_once(&r).await {
                Err(e) if e.code == "elsewhere" && !moved => moved = true,
                Err(e) if e.passing() && tries + 1 < TRIES => {
                    pause(tries).await;
                    tries += 1;
                }
                r => return r,
            }
        }
    }

    pub async fn buckets(&self) -> Res<Vec<String>> {
        let text = self.send(Request::new(Method::GET, "", "")).await?.text().await.map_err(network)?;
        let mut out = Vec::new();
        xml(
            &text,
            |parent, name, v| {
                if (parent, name) == ("Bucket", "Name") {
                    out.push(v.to_string());
                }
            },
            |_| {},
        )?;
        out.sort();
        Ok(out)
    }

    /// Whether the key may list this bucket.
    pub async fn can_list(&self, bucket: &str) -> Res<()> {
        self.list_page(bucket, "", true, &Range { lo: String::new(), hi: None, token: None, pages: 0 }, 1).await.map(drop)
    }

    async fn list_page(&self, bucket: &str, prefix: &str, delimited: bool, r: &Range, most: u32) -> Res<ListPage> {
        let mut tries = 0;
        loop {
            let mut q = Request::new(Method::GET, bucket, "").query("list-type", "2").query("max-keys", most.to_string()).query("encoding-type", "url").query("prefix", prefix);
            if delimited {
                q = q.query("delimiter", "/");
            }
            match &r.token {
                Some(t) => q = q.query("continuation-token", t.as_str()),
                None if !r.lo.is_empty() => q = q.query("start-after", r.lo.as_str()),
                None => {}
            }
            match self.send(q).await?.text().await {
                Ok(t) => return parse_list(&t),
                Err(e) if tries + 1 >= TRIES => return Err(network(e)),
                Err(_) => {
                    pause(tries).await;
                    tries += 1;
                }
            }
        }
    }

    /// Cuts the rest of a range: at each place, one key asked for tells whether anything comes
    /// before the next. The pieces that hold something, the range itself first.
    async fn cut(&self, bucket: &str, prefix: &str, delimited: bool, mut r: Range, cuts: Vec<String>) -> Res<Vec<Range>> {
        let mut asked = JoinSet::new();
        for (i, c) in cuts.iter().enumerate() {
            let (me, bucket, prefix) = (self.clone(), bucket.to_string(), prefix.to_string());
            let probe = Range { lo: c.clone(), hi: None, token: None, pages: 0 };
            asked.spawn(async move { (i, me.list_page(&bucket, &prefix, delimited, &probe, 1).await) });
        }
        let end = r.hi.replace(cuts[0].clone());
        let limit = |i: usize| cuts.get(i + 1).cloned().or_else(|| end.clone());
        let mut found = vec![false; cuts.len()];
        while let Some(done) = asked.join_next().await {
            let (i, page) = done.map_err(|e| Error::local(e.to_string()))?;
            found[i] = page?.entries.first().is_some_and(|o| limit(i).is_none_or(|h| o.key <= h));
        }
        let mut out = vec![r];
        out.extend((0..cuts.len()).filter(|i| found[*i]).map(|i| Range { lo: cuts[i].clone(), hi: limit(i), token: None, pages: 0 }));
        Ok(out)
    }

    /// Lists everything under `prefix` (`delimited`: only its first level), page by page, in no
    /// order, into `tx`. S3 only gives a thousand keys at a time, each page naming the next: a
    /// long listing is cut in ranges of keys read in parallel, and cut again whenever hands are
    /// free. Stops by itself when nobody listens any more.
    pub async fn walk(&self, bucket: &str, prefix: &str, delimited: bool, tx: mpsc::Sender<Vec<Object>>) -> Res<()> {
        enum Step {
            Page(Range, ListPage),
            Cut(Vec<Range>),
        }
        let mut queue = vec![Range { lo: String::new(), hi: None, token: None, pages: 0 }];
        let mut running: JoinSet<Res<Step>> = JoinSet::new();
        let mut cutting = 0;
        // A server that ignores `start-after`: right all the same, but not worth cutting.
        let mut can_cut = true;
        loop {
            while running.len() < LIST_PARALLEL
                && let Some(r) = queue.pop()
            {
                let (me, bucket, prefix) = (self.clone(), bucket.to_string(), prefix.to_string());
                running.spawn(async move { me.list_page(&bucket, &prefix, delimited, &r, 1000).await.map(|p| Step::Page(r, p)) });
            }
            let Some(done) = running.join_next().await else { return Ok(()) };
            let (mut r, ListPage { mut entries, next }) = match done.map_err(|e| Error::local(e.to_string()))?? {
                Step::Page(r, p) => (r, p),
                Step::Cut(ranges) => {
                    cutting -= 1;
                    queue.extend(ranges);
                    continue;
                }
            };
            let ends = entries.first().zip(entries.last()).map(|(a, b)| (a.key.clone(), b.key.clone()));
            if let Some((first, _)) = &ends
                && !r.lo.is_empty()
                && *first <= r.lo
            {
                can_cut = false;
            }
            let over = ends.as_ref().zip(r.hi.as_ref()).is_some_and(|((_, last), hi)| last >= hi);
            entries.retain(|o| (r.lo.is_empty() || o.key > r.lo) && r.hi.as_ref().is_none_or(|h| o.key <= *h));
            if let Some(next) = next
                && !over
            {
                if r.token.as_ref() == Some(&next) {
                    return Err(Error::local("le serveur renvoie sans fin la même page"));
                }
                r.token = Some(next);
                r.pages += 1;
                // Three pages read in a row: probably as many to come, worth the cost of a cut.
                let cuts = match &ends {
                    Some((first, last)) if can_cut && r.pages >= 3 && cutting < 2 && queue.is_empty() && running.len() < LIST_PARALLEL / 2 => cuts(prefix.len(), first, last, r.hi.as_deref()),
                    _ => Vec::new(),
                };
                if cuts.is_empty() {
                    queue.push(r);
                } else {
                    r.pages = 0;
                    cutting += 1;
                    let (me, bucket, prefix) = (self.clone(), bucket.to_string(), prefix.to_string());
                    running.spawn(async move { me.cut(&bucket, &prefix, delimited, r, cuts).await.map(Step::Cut) });
                }
            }
            if !entries.is_empty() && tx.send(entries).await.is_err() {
                return Ok(());
            }
        }
    }

    /// Size and tag of an object; None if there is none.
    pub async fn head(&self, bucket: &str, key: &str) -> Res<Option<(u64, String)>> {
        match self.send(Request::new(Method::HEAD, bucket, key)).await {
            Ok(r) => {
                let h = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                Ok(Some((h("content-length").parse().unwrap_or(0), h("etag").trim_matches('"').to_string())))
            }
            Err(e) if e.status == 404 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether anyone may read the object, by its ACL (a bucket policy may say otherwise).
    pub async fn is_public(&self, bucket: &str, key: &str) -> Res<bool> {
        let text = self.send(Request::new(Method::GET, bucket, key).query("acl", "")).await?.text().await.map_err(network)?;
        Ok(acl_is_public(&text))
    }

    pub async fn set_public(&self, bucket: &str, key: &str, public: bool) -> Res<()> {
        self.send(Request::new(Method::PUT, bucket, key).query("acl", "").header("x-amz-acl", if public { "public-read" } else { "private" })).await.map(drop)
    }

    /// The marker other tools use for an empty folder.
    pub async fn create_folder(&self, bucket: &str, key: &str) -> Res<()> {
        self.send(Request::new(Method::PUT, bucket, key)).await.map(drop)
    }

    /// Deletes up to a thousand objects in one request; those refused, with why.
    pub async fn delete(&self, bucket: &str, keys: &[String]) -> Res<Vec<(String, String)>> {
        let mut body = String::with_capacity(keys.len() * 80 + 64);
        body.push_str("<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Quiet>true</Quiet>");
        for k in keys {
            body.push_str("<Object><Key>");
            body.push_str(&xml_escape(k));
            body.push_str("</Key></Object>");
        }
        body.push_str("</Delete>");
        let md5 = B64.encode(md5::Md5::digest(body.as_bytes()));
        let sent = self.send(Request::new(Method::POST, bucket, "").query("delete", "").header("content-md5", md5).header("content-type", "application/xml").body(body)).await;
        let text = match sent {
            Ok(r) => r.text().await.map_err(network)?,
            // Storages without the grouped deletion: one by one.
            Err(e) if e.status == 501 || e.code == "NotImplemented" => {
                let mut refused = Vec::new();
                for k in keys {
                    if let Err(e) = self.send(Request::new(Method::DELETE, bucket, k)).await {
                        refused.push((k.clone(), e.to_string()));
                    }
                }
                return Ok(refused);
            }
            Err(e) => return Err(e),
        };
        parse_deleted(&text)
    }

    /// A link that downloads the object without any key, for `secs` seconds (seven days at most).
    pub fn link(&self, bucket: &str, key: &str, secs: u64, attachment: bool) -> String {
        self.link_at(bucket, key, secs, attachment, SystemTime::now())
    }

    fn link_at(&self, bucket: &str, key: &str, secs: u64, attachment: bool, now: SystemTime) -> String {
        let region = self.region_of(bucket);
        let (host, path) = self.address(bucket, key, &region);
        let (day, full) = stamp(now);
        let mut q = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_string()),
            ("X-Amz-Credential", format!("{}/{day}/{region}/s3/aws4_request", self.0.access_key)),
            ("X-Amz-Date", full.clone()),
            ("X-Amz-Expires", secs.clamp(1, MAX_LINK_SECS).to_string()),
            ("X-Amz-SignedHeaders", "host".to_string()),
        ];
        if attachment {
            let name = key.rsplit('/').next().unwrap_or(key);
            q.push(("response-content-disposition", format!("attachment; filename*=UTF-8''{}", encode(name, false))));
        }
        let query = canonical_query(&q);
        let signature = self.sign(&day, &full, &region, &format!("GET\n{path}\n{query}\nhost:{host}\n\nhost\n{UNSIGNED}"));
        format!("{}://{host}{path}?{query}&X-Amz-Signature={signature}", self.0.scheme)
    }

    /// The plain address of an object: works for anyone once the object is public.
    pub fn url(&self, bucket: &str, key: &str) -> String {
        let (host, path) = self.address(bucket, key, &self.region_of(bucket));
        format!("{}://{host}{path}", self.0.scheme)
    }
}

pub(crate) fn network(e: reqwest::Error) -> Error {
    // Without the address: a signed one is as good as a key.
    let e = e.without_url();
    let mut text = e.to_string();
    let mut cause: Option<&dyn std::error::Error> = std::error::Error::source(&e);
    while let Some(c) = cause {
        text = c.to_string();
        cause = c.source();
    }
    Error { status: 0, code: "network".into(), message: if e.is_timeout() { "le serveur ne répond pas".into() } else { format!("réseau : {text}") } }
}

pub(crate) async fn pause(tries: u32) {
    let mut r = [0u8; 1];
    crate::config::getrandom(&mut r);
    // Up to a half more, at random: the parallel requests do not all come back together.
    let ms = 200u64 << tries;
    tokio::time::sleep(Duration::from_millis(ms + ms * u64::from(r[0]) / 512)).await;
}

fn acl_is_public(text: &str) -> bool {
    let state = std::cell::RefCell::new((false, false, false));
    let _ = xml(
        text,
        |parent, name, v| {
            let mut s = state.borrow_mut();
            match (parent, name) {
                ("Grantee", "URI") => s.0 = v.trim().ends_with("/global/AllUsers"),
                ("Grant", "Permission") => s.1 = matches!(v.trim(), "READ" | "FULL_CONTROL"),
                _ => {}
            }
        },
        |name| {
            if name == "Grant" {
                let mut s = state.borrow_mut();
                s.2 |= s.0 && s.1;
                (s.0, s.1) = (false, false);
            }
        },
    );
    state.into_inner().2
}

fn parse_deleted(text: &str) -> Res<Vec<(String, String)>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let state = std::cell::RefCell::new((String::new(), error_of(200, ""), Vec::new()));
    xml(
        text,
        |parent, name, v| {
            let mut s = state.borrow_mut();
            match (parent, name) {
                ("Error", "Key") => s.0 = v.to_string(),
                ("Error", "Code") => s.1.code = v.to_string(),
                ("Error", "Message") => s.1.message = v.to_string(),
                _ => {}
            }
        },
        |name| {
            if name == "Error" {
                let mut s = state.borrow_mut();
                let (k, e) = (std::mem::take(&mut s.0), std::mem::replace(&mut s.1, error_of(200, "")));
                s.2.push((k, e.to_string()));
            }
        },
    )?;
    Ok(state.into_inner().2)
}

/// Multipart uploads: the three requests around the parts.
impl Client {
    pub(crate) async fn multipart_start(&self, bucket: &str, key: &str, headers: &[(&'static str, String)]) -> Res<String> {
        let mut r = Request::new(Method::POST, bucket, key).query("uploads", "");
        r.headers = headers.to_vec();
        let text = self.send(r).await?.text().await.map_err(network)?;
        let mut id = String::new();
        xml(&text, |_, name, v| if name == "UploadId" { id = v.to_string() }, |_| {})?;
        if id.is_empty() { Err(Error::local("envoi en plusieurs parties refusé par le serveur")) } else { Ok(id) }
    }

    pub(crate) async fn multipart_end(&self, bucket: &str, key: &str, id: &str, tags: &[String]) -> Res<()> {
        let mut body = String::from("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
        for (i, t) in tags.iter().enumerate() {
            body.push_str(&format!("<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>", i + 1, xml_escape(t)));
        }
        body.push_str("</CompleteMultipartUpload>");
        let text = self.send(Request::new(Method::POST, bucket, key).query("uploadId", id).header("content-type", "application/xml").body(body)).await?.text().await.map_err(network)?;
        // This one can fail with a 200.
        let e = error_of(StatusCode::OK.as_u16(), &text);
        if e.code.is_empty() { Ok(()) } else { Err(e) }
    }

    pub(crate) async fn multipart_abort(&self, bucket: &str, key: &str, id: &str) -> Res<()> {
        self.send(Request::new(Method::DELETE, bucket, key).query("uploadId", id)).await.map(drop)
    }
}

/// Asked to stop: checked by the loops, awaited by the requests.
#[derive(Default)]
pub struct Cancel {
    on: AtomicBool,
    wake: tokio::sync::Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.on.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }
    pub async fn wait(&self) {
        let n = self.wake.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        if !self.is_on() {
            n.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aws_example(virtual_host: bool) -> Client {
        let mut a = S3Account::new("x");
        a.region = "us-east-1".into();
        a.endpoint = "https://s3.amazonaws.com".into();
        a.access_key = "AKIAIOSFODNN7EXAMPLE".into();
        a.virtual_host = virtual_host;
        Client::new(&a, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()).unwrap()
    }

    /// The example of the AWS documentation ("Authenticating Requests: Using Query Parameters").
    #[test]
    fn signed_link_of_the_aws_documentation() {
        let at = UNIX_EPOCH + Duration::from_secs(parse_date("2013-05-24T00:00:00Z") as u64);
        let l = aws_example(true).link_at("examplebucket", "test.txt", 86_400, false, at);
        assert!(l.starts_with("https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256"), "{l}");
        assert!(l.ends_with("X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"), "{l}");
    }

    #[test]
    fn addresses() {
        let c = aws_example(false);
        assert_eq!(c.url("b", "a b/é+.txt"), "https://s3.amazonaws.com/b/a%20b/%C3%A9%2B.txt");
        assert_eq!(c.address("b", "", "us-east-1").1, "/b");
        assert_eq!(c.address("b", "x/", "us-east-1").1, "/b/x/");
        assert_eq!(c.address("", "", "us-east-1").1, "/");
        assert_eq!(c.address("b", "k", "eu-west-3").0, "s3.eu-west-3.amazonaws.com");
        assert!(Client::new(&S3Account { endpoint: "https://h/bucket".into(), ..S3Account::new("x") }, String::new()).is_err());
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("1970-01-02T00:00:01.000Z"), 86_401);
        assert_eq!(show_date(parse_date("2026-02-28T23:30:00Z"), 3600), "2026-03-01 00:30");
        assert_eq!(stamp(UNIX_EPOCH + Duration::from_secs(1_709_210_096)).1, "20240229T123456Z");
    }

    #[test]
    fn list_answer() {
        let p = parse_list(
            r#"<?xml version="1.0"?><ListBucketResult xmlns="x"><Prefix>a/</Prefix><IsTruncated>true</IsTruncated><EncodingType>url</EncodingType><NextContinuationToken>t&amp;1</NextContinuationToken>
            <Contents><Key>a/z+%26%2B.txt</Key><LastModified>1970-01-01T00:01:00.000Z</LastModified><ETag>&quot;abc&quot;</ETag><Size>12</Size><Owner><ID>1</ID></Owner></Contents>
            <CommonPrefixes><Prefix>a/b/</Prefix></CommonPrefixes></ListBucketResult>"#,
        )
        .unwrap();
        assert_eq!(p.next.as_deref(), Some("t&1"));
        assert_eq!(p.entries.len(), 2);
        assert!(p.entries[0].prefix && p.entries[0].key == "a/b/");
        assert_eq!(p.entries[1], Object { key: "a/z &+.txt".into(), size: 12, modified: 60, etag: "abc".into(), prefix: false });
        // Cut on the way: an error, never a shorter list.
        assert!(parse_list("<ListBucketResult><Contents><Key>a</Key>").is_err());
        // Not URL-encoded: `+` and `%` are letters like any other.
        assert_eq!(parse_list("<ListBucketResult><Contents><Key>a+%41</Key></Contents></ListBucketResult>").unwrap().entries[0].key, "a+%41");
    }

    #[test]
    fn acl_and_deletion_answers() {
        let g = |uri: &str, p: &str| format!("<AccessControlPolicy><AccessControlList><Grant><Grantee><ID>me</ID></Grantee><Permission>FULL_CONTROL</Permission></Grant><Grant><Grantee><URI>{uri}</URI></Grantee><Permission>{p}</Permission></Grant></AccessControlList></AccessControlPolicy>");
        assert!(acl_is_public(&g("http://acs.amazonaws.com/groups/global/AllUsers", "READ")));
        assert!(!acl_is_public(&g("http://acs.amazonaws.com/groups/global/AllUsers", "WRITE")));
        assert!(!acl_is_public(&g("http://acs.amazonaws.com/groups/global/AuthenticatedUsers", "READ")));
        let r = parse_deleted("<DeleteResult><Error><Key>a</Key><Code>AccessDenied</Code><Message>no</Message></Error></DeleteResult>").unwrap();
        assert_eq!(r[0].0, "a");
        assert!(r[0].1.contains("accès refusé"));
        assert!(parse_deleted("<DeleteResult/>").unwrap().is_empty());
    }

    #[test]
    fn cuts_follow_the_first_letter_that_differs() {
        assert_eq!(cuts(2, "d/07a", "d/1ff", Some("d/5")), ["d/2", "d/3", "d/4"]);
        assert_eq!(cuts(0, "x", "x", None), ["y", "z"]);
        let all = cuts(0, "x/a7", "x/a8", None);
        assert!(all.is_sorted() && all.contains(&"x/b".to_string()) && all.contains(&"y".to_string()));
        assert!(cuts(2, "d/é1", "d/è9", None).is_empty(), "never inside a letter");
    }
}
