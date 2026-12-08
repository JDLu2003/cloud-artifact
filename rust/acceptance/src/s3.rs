//! 测试用的 S3 兼容存储：只实现服务端用到的 HEAD、PUT、GET、DELETE 和 ListObjectsV2，不校验签名。
//! 对象以文件形式存在一个目录里，键就是相对路径，方便测试直接检查，也方便交给 Worker 读取。

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct FakeS3 {
    pub endpoint: String,
    pub bucket: String,
    pub root: PathBuf,
    server: Arc<tiny_http::Server>,
    _dir: tempfile::TempDir,
}

impl FakeS3 {
    pub fn start() -> FakeS3 {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", server.server_addr().to_ip().unwrap());
        let bucket = "bucket".to_string();
        let (srv, r, b) = (server.clone(), root.clone(), bucket.clone());
        std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                handle(req, &r, &b);
            }
        });
        FakeS3 { endpoint, bucket, root, server, _dir: dir }
    }

    /// 服务端连接这个存储需要的环境变量。
    pub fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("ARTIFACT_S3_ENDPOINT", self.endpoint.clone()),
            ("ARTIFACT_S3_BUCKET", self.bucket.clone()),
            ("ARTIFACT_S3_ACCESS_KEY", "test".into()),
            ("ARTIFACT_S3_SECRET_KEY", "test".into()),
        ]
    }

    pub fn keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.root, &self.root, &mut out);
        out.sort();
        out
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        std::fs::read(self.root.join(key)).ok()
    }
}

impl Drop for FakeS3 {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else {
            out.push(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

fn handle(mut req: tiny_http::Request, root: &Path, bucket: &str) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy().into_owned();
    let key = path.trim_start_matches('/').strip_prefix(bucket).unwrap_or("").trim_start_matches('/').to_string();
    let file = root.join(&key);
    let resp = |code: u16, body: Vec<u8>| tiny_http::Response::from_data(body).with_status_code(code);
    let method = req.method().as_str().to_string();
    let r = match method.as_str() {
        "GET" if key.is_empty() => {
            let prefix = query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| *k == "prefix")
                .map(|(_, v)| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
                .unwrap_or_default();
            let mut keys = Vec::new();
            walk(root, root, &mut keys);
            keys.sort();
            let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult><IsTruncated>false</IsTruncated>");
            for k in keys.iter().filter(|k| k.starts_with(&prefix)) {
                let size = std::fs::metadata(root.join(k)).map(|m| m.len()).unwrap_or(0);
                xml += &format!("<Contents><Key>{}</Key><Size>{size}</Size><LastModified>2026-01-01T00:00:00.000Z</LastModified></Contents>", escape(k));
            }
            xml += "</ListBucketResult>";
            resp(200, xml.into_bytes())
        }
        "PUT" => {
            let mut body = Vec::new();
            std::io::Read::read_to_end(req.as_reader(), &mut body).unwrap();
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, body).unwrap();
            resp(200, vec![])
        }
        "GET" | "HEAD" => match std::fs::read(&file) {
            Ok(b) if method == "GET" => resp(200, b),
            Ok(b) => resp(200, vec![]).with_header(tiny_http::Header::from_bytes("Content-Length", b.len().to_string()).unwrap()),
            Err(_) => resp(404, b"<Error><Code>NoSuchKey</Code></Error>".to_vec()),
        },
        "DELETE" => {
            let _ = std::fs::remove_file(&file);
            resp(204, vec![])
        }
        _ => resp(405, vec![]),
    };
    let _ = req.respond(r);
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
