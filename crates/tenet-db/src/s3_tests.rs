//! The S3 client against a real server on this machine (`rclone serve s3`), when rclone is there.

use super::*;
use crate::config::S3Account;
use std::process::{Child, Command, Stdio};

struct Server {
    child: Child,
    dir: PathBuf,
    client: Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A server on a folder with an empty bucket `b`, and a folder `local` beside.
fn server() -> Option<Server> {
    let dir = std::env::temp_dir().join(format!("tenet-s3-test-{}", crate::config::new_id()));
    std::fs::create_dir_all(dir.join("root/b")).unwrap();
    std::fs::create_dir_all(dir.join("local")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let child = Command::new("rclone")
        .args(["serve", "s3", "--config", "/dev/null", "--vfs-cache-mode", "off", "--auth-key", "access,secret", "--addr", &format!("127.0.0.1:{port}")])
        .arg(dir.join("root"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        eprintln!("rclone absent : test ignoré");
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    };
    let mut a = S3Account::new("test");
    a.endpoint = format!("http://127.0.0.1:{port}");
    a.region = "us-east-1".into();
    a.access_key = "access".into();
    let s = Server { child, dir, client: Client::new(&a, "secret".into()).unwrap() };
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("rclone ne répond pas");
}

fn go(s: &Server, task: Task) -> Arc<Progress> {
    let p = Arc::new(Progress::default());
    runtime().block_on(run(s.client.clone(), "b".into(), task, p.clone(), Arc::default())).unwrap();
    p
}

fn n(a: &AtomicU64) -> u64 {
    a.load(Ordering::Relaxed)
}

fn folder(key: &str) -> Object {
    Object { key: key.into(), size: 0, modified: 0, etag: String::new(), prefix: true }
}

fn list(s: &Server, prefix: &str, delimited: bool) -> Vec<Object> {
    runtime().block_on(async {
        let (tx, mut rx) = mpsc::channel(4);
        let walk = s.client.walk("b", prefix, delimited, tx);
        let all = async {
            let mut v = Vec::new();
            while let Some(p) = rx.recv().await {
                v.extend(p);
            }
            v
        };
        let (r, mut v) = tokio::join!(walk, all);
        r.unwrap();
        v.sort_by(|a, b| a.key.cmp(&b.key));
        v
    })
}

#[test]
fn a_branch_goes_up_down_and_away() {
    let Some(s) = server() else { return };
    assert_eq!(runtime().block_on(s.client.buckets()).unwrap(), ["b"]);
    let src = s.dir.join("local/été & co");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    let big: Vec<u8> = (0..40 * MIB as u32 + 12_345).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("empty"), b"").unwrap();
    std::fs::write(src.join("sub/a+b %41.txt"), b"plus").unwrap();
    std::fs::write(src.join("sub/deep/x.json"), b"{}").unwrap();

    let up = || Task::Upload { paths: vec![src.clone()], prefix: "in/".into(), public: false };
    let p = go(&s, up());
    assert_eq!((n(&p.files), n(&p.failed), n(&p.skipped)), (4, 0, 0), "{:?}", p.errors.lock());
    assert_eq!(n(&p.bytes), big.len() as u64 + 6);
    // Sent again: nothing goes; one file changed, same size: it alone goes.
    let p = go(&s, up());
    assert_eq!((n(&p.files), n(&p.failed)), (0, 0), "{:?}", p.errors.lock());
    assert_eq!(n(&p.skipped), 4);
    std::fs::write(src.join("sub/a+b %41.txt"), b"PLUS").unwrap();
    assert_eq!(n(&go(&s, up()).files), 1);

    let first = list(&s, "in/été & co/", true);
    assert_eq!(first.iter().map(|o| (o.key.as_str(), o.prefix)).collect::<Vec<_>>(), [("in/été & co/big.bin", false), ("in/été & co/empty", false), ("in/été & co/sub/", true)]);

    let (total, children) = runtime().block_on(measure(s.client.clone(), "b".into(), "in/été & co/".into(), Arc::default(), Arc::default())).unwrap();
    assert_eq!(total, Size { objects: 4, bytes: big.len() as u64 + 6 });
    assert_eq!(children["in/été & co/sub/"], Size { objects: 2, bytes: 6 });

    let dest = s.dir.join("local/out");
    let down = || Task::Download { items: vec![folder("in/été & co/")], base: "in/".into(), dest: dest.clone() };
    let p = go(&s, down());
    assert_eq!((n(&p.files), n(&p.failed)), (4, 0), "{:?}", p.errors.lock());
    assert!(std::fs::read(dest.join("été & co/big.bin")).unwrap() == big, "parts at their place");
    assert_eq!(std::fs::read(dest.join("été & co/sub/a+b %41.txt")).unwrap(), b"PLUS");
    assert_eq!(n(&go(&s, down()).skipped), 4);
    assert!(std::fs::read_dir(dest.join("été & co")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".part")));

    // A signed link works without a key; the plain address does not.
    let get = |url: String| runtime().block_on(async { reqwest::get(url).await.unwrap().status().as_u16() });
    assert_eq!(get(s.client.link("b", "in/été & co/sub/a+b %41.txt", 60, true)), 200);
    assert_eq!(get(s.client.url("b", "in/été & co/sub/a+b %41.txt")), 403);

    let p = go(&s, Task::Delete { items: vec![folder("in/été & co/sub/")] });
    assert_eq!((n(&p.files), n(&p.failed)), (2, 0), "{:?}", p.errors.lock());
    assert_eq!(list(&s, "", false).len(), 2);
}

/// A storage in memory that answers after 15 ms, as S3 does over the network: lists (a thousand
/// keys a page), deletes in groups, keeps the visibility, and fails once in a while.
struct Fake {
    keys: Mutex<std::collections::BTreeMap<String, bool>>,
    requests: AtomicU64,
    fail_every: u64,
}

fn fake(keys: impl IntoIterator<Item = String>, fail_every: u64) -> (Arc<Fake>, Client) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = Arc::new(Fake { keys: Mutex::new(keys.into_iter().map(|k| (k, false)).collect()), requests: AtomicU64::new(0), fail_every });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut a = S3Account::new("fake");
    a.endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = f.clone();
    runtime().spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        while let Ok((mut c, _)) = listener.accept().await {
            let f = server.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                loop {
                    let head = loop {
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                        if c.read_buf(&mut buf).await.unwrap_or(0) == 0 {
                            return;
                        }
                    };
                    let text = String::from_utf8(buf[..head].to_vec()).unwrap();
                    let len: usize = text.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                    while buf.len() < head + len {
                        c.read_buf(&mut buf).await.unwrap();
                    }
                    let body = String::from_utf8_lossy(&buf[head..head + len]).into_owned();
                    buf.drain(..head + len);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let n = f.requests.fetch_add(1, Ordering::Relaxed) + 1;
                    let (status, out) = if f.fail_every > 0 && n % f.fail_every == 0 { ("503 Slow Down", "<Error><Code>SlowDown</Code></Error>".to_string()) } else { ("200 OK", f.answer(&text, &body)) };
                    if c.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{out}", out.len()).as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (f, Client::new(&a, "secret".into()).unwrap())
}

impl Fake {
    fn answer(&self, head: &str, body: &str) -> String {
        use std::ops::Bound::{Excluded, Unbounded};
        let target = head.split(' ').nth(1).unwrap();
        let url = reqwest::Url::parse(&format!("http://x{target}")).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let mut keys = self.keys.lock().unwrap();
        if q.contains_key("delete") {
            for k in body.split("<Key>").skip(1) {
                keys.remove(k.split("</Key>").next().unwrap());
            }
            return String::new();
        }
        if q.contains_key("acl") {
            let v = keys.get_mut(url.path().strip_prefix("/b/").unwrap()).unwrap();
            if head.starts_with("PUT") {
                *v = head.contains("x-amz-acl: public-read");
                return String::new();
            }
            let all = "<Grant><Grantee><URI>http://acs.amazonaws.com/groups/global/AllUsers</URI></Grantee><Permission>READ</Permission></Grant>";
            return format!("<AccessControlPolicy><AccessControlList>{}</AccessControlList></AccessControlPolicy>", if *v { all } else { "" });
        }
        let prefix = &q["prefix"];
        let after = q.get("continuation-token").or(q.get("start-after")).cloned().unwrap_or_default();
        let from = after.max(prefix.clone());
        let most: usize = q["max-keys"].parse().unwrap();
        let mut out = String::from("<ListBucketResult>");
        let (mut n, mut last) = (0, String::new());
        for k in keys.range::<String, _>((Excluded(&from), Unbounded)).map(|(k, _)| k).take_while(|k| k.starts_with(prefix.as_str())) {
            let entry = match k[prefix.len()..].find('/') {
                Some(i) if q.contains_key("delimiter") => &k[..prefix.len() + i + 1],
                _ => k.as_str(),
            };
            if entry <= last.as_str() || k.starts_with(&from) && from.ends_with('/') && from != *prefix {
                continue;
            }
            if n == most {
                out.push_str(&format!("<IsTruncated>true</IsTruncated><NextContinuationToken>{last}</NextContinuationToken>"));
                break;
            }
            n += 1;
            last = entry.to_string();
            out.push_str(&if entry.ends_with('/') { format!("<CommonPrefixes><Prefix>{entry}</Prefix></CommonPrefixes>") } else { format!("<Contents><Key>{entry}</Key><Size>2</Size></Contents>") });
        }
        out + "</ListBucketResult>"
    }
}

/// A hundred thousand keys, in folders of very different sizes: each one once, whatever the cuts
/// and the failures on the way, and far sooner than page after page.
#[test]
fn a_long_listing_is_whole_and_parallel() {
    let want: std::collections::BTreeSet<String> = (0..100_000u32)
        .map(|i| match i % 10 {
            0 => format!("logs/2026/{:02}/{i}.log", i % 28),
            1 => format!("Z{i}"),
            2 => format!("clients/{}/docs/{i}.pdf", i % 3000),
            _ => format!("img/{:08x}.png", i.wrapping_mul(2_654_435_761)),
        })
        .collect();
    let fails = std::env::var("S3_FAILS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    let (f, client) = fake(want.iter().cloned(), fails);
    let gather = |prefix: &'static str, delimited: bool| {
        runtime().block_on(async {
            let (tx, mut rx) = mpsc::channel(4);
            let walk = client.walk("b", prefix, delimited, tx);
            let all = async {
                let mut v = Vec::new();
                while let Some(p) = rx.recv().await {
                    v.extend(p.into_iter().map(|o| o.key));
                }
                v
            };
            let (r, mut v) = tokio::join!(walk, all);
            r.unwrap();
            v.sort();
            v
        })
    };
    let t = std::time::Instant::now();
    let got = gather("", false);
    let (took, asked) = (t.elapsed(), n(&f.requests));
    eprintln!("100 000 clés : {took:?}, {asked} requêtes (page après page : 100 requêtes, au moins 1,5 s)");
    assert_eq!(got.len(), want.len());
    assert!(got.iter().eq(want.iter()));
    assert!(asked < 1000, "{asked}");
    assert_eq!(gather("clients/", true).len(), want.iter().filter_map(|k| k.strip_prefix("clients/")?.split('/').next()).collect::<std::collections::HashSet<_>>().len());

    let work = |task| {
        let p = Arc::new(Progress::default());
        runtime().block_on(run(client.clone(), "b".into(), task, p.clone(), Arc::default())).unwrap();
        assert_eq!(n(&p.failed), 0, "{:?}", p.errors.lock());
        n(&p.files)
    };
    assert_eq!(work(Task::Visibility { items: vec![folder("logs/2026/07/")], public: true }) as usize, f.keys.lock().unwrap().values().filter(|v| **v).count());
    let asked: Vec<String> = want.iter().filter(|k| k.starts_with("logs/2026/07/") || k.starts_with("logs/2026/08/")).cloned().collect();
    let told = Mutex::new(HashMap::new());
    runtime().block_on(visibilities(client.clone(), "b".into(), asked.clone(), Arc::default(), |k, r| drop(told.lock().unwrap().insert(k, r)))).unwrap();
    let told = told.into_inner().unwrap();
    assert_eq!(told.len(), asked.len());
    assert!(told.iter().all(|(k, r)| *r == Ok(k.starts_with("logs/2026/07/"))));
    let img = want.iter().filter(|k| k.starts_with("img/")).count();
    assert_eq!(work(Task::Delete { items: vec![folder("img/")] }) as usize, img);
    assert_eq!(f.keys.lock().unwrap().len(), want.len() - img);
}

#[test]
fn errors_are_told() {
    let Some(s) = server() else { return };
    let p = go(&s, Task::DownloadAs { item: Object { key: "none".into(), size: 3, modified: 0, etag: String::new(), prefix: false }, path: s.dir.join("local/none") });
    assert_eq!(n(&p.failed), 1);
    assert!(!s.dir.join("local/none").exists());
    assert_eq!(std::fs::read_dir(s.dir.join("local")).unwrap().count(), 0, "no half file left");
    let cancel = Arc::new(Cancel::default());
    cancel.cancel();
    let r = runtime().block_on(run(s.client.clone(), "b".into(), Task::Delete { items: vec![folder("x/")] }, Arc::default(), cancel));
    assert_eq!(r, Err("arrêté".into()));
}

#[test]
fn local_paths_stay_under_the_folder() {
    let d = Path::new("/d");
    assert_eq!(local_path(d, "a/b.txt"), Some(PathBuf::from("/d/a/b.txt")));
    for bad in ["../x", "a/../../x", "/etc/passwd", "a//b", "", ".", "a/"] {
        assert_eq!(local_path(d, bad), None, "{bad}");
    }
}

#[test]
fn part_sizes() {
    assert_eq!(put_part(1), 8 * MIB);
    let five_tb = 5 << 40;
    assert!(five_tb / put_part(five_tb) <= 10_000);
}
