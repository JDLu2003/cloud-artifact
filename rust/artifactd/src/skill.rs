//! 技能包：随服务发布的 agent 技能（说明、脚本、模板），以及签发 Key 后给用户的接入提示词。

use flate2::{Compression, write::GzEncoder};
use include_dir::{Dir, include_dir};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

static SKILL: Dir = include_dir!("$CARGO_MANIFEST_DIR/../../skill/artifact");
const NAME: &str = "artifact";
const REPO: &str = "JDLu2003/cloud-artifact";
const REF: &str = "main";

pub struct Pack {
    pub version: String,
    files: Vec<&'static include_dir::File<'static>>,
    built: u64,
    tarballs: Mutex<HashMap<String, Vec<u8>>>,
}

fn walk(d: &'static Dir<'static>, out: &mut Vec<&'static include_dir::File<'static>>) {
    out.extend(d.files());
    d.dirs().for_each(|s| walk(s, out));
}

fn is_text(name: &str) -> bool {
    ["md", "py", "txt", "html", "css", "js", "json", "sh", "svg"].contains(&crate::files::ext(name).as_str())
}

impl Pack {
    pub fn new() -> Pack {
        let mut files = vec![];
        walk(&SKILL, &mut files);
        files.sort_by_key(|f| f.path());
        let mut h = Sha256::new();
        for f in &files {
            h.update(f.path().to_string_lossy().as_bytes());
            h.update(f.contents());
        }
        let version = crate::tokens::hex(&h.finalize())[..10].to_string();
        Pack { version, files, built: crate::now() as u64, tarballs: Mutex::default() }
    }

    pub fn names(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path().to_string_lossy().into_owned()).collect()
    }

    /// 一个文件的内容；文本文件里的服务地址和版本占位符替换成实际值。
    pub fn file(&self, name: &str, server: &str) -> Option<Vec<u8>> {
        let f = SKILL.get_file(name)?;
        Some(if is_text(name) {
            String::from_utf8_lossy(f.contents()).replace("{{SERVER_URL}}", server).replace("{{SKILL_VERSION}}", &self.version).into_bytes()
        } else {
            f.contents().to_vec()
        })
    }

    /// 整个技能目录的 tar.gz，顶层目录为 artifact/。
    pub fn tarball(&self, server: &str) -> std::io::Result<Vec<u8>> {
        if let Some(b) = self.tarballs.lock().unwrap().get(server) {
            return Ok(b.clone());
        }
        let mut tw = tar::Builder::new(GzEncoder::new(vec![], Compression::default()));
        let mut dirs = std::collections::HashSet::new();
        let header = |path: &str, mode: u32, size: u64, kind: tar::EntryType| {
            let mut h = tar::Header::new_ustar();
            h.set_path(path).unwrap();
            h.set_mode(mode);
            h.set_size(size);
            h.set_mtime(self.built);
            h.set_entry_type(kind);
            h.set_cksum();
            h
        };
        for name in self.names() {
            let mut d = String::new();
            for part in std::iter::once("").chain(name.split('/').rev().skip(1).collect::<Vec<_>>().into_iter().rev()) {
                if !part.is_empty() {
                    d = format!("{d}{part}/");
                }
                let full = format!("{NAME}/{d}");
                if dirs.insert(full.clone()) {
                    tw.append(&header(&full, 0o755, 0, tar::EntryType::Directory), std::io::empty())?;
                }
            }
            let data = self.file(&name, server).unwrap_or_default();
            let mode = if name.starts_with("scripts/") { 0o755 } else { 0o644 };
            tw.append(&header(&format!("{NAME}/{name}"), mode, data.len() as u64, tar::EntryType::Regular), data.as_slice())?;
        }
        let b = tw.into_inner()?.finish()?;
        self.tarballs.lock().unwrap().insert(server.to_string(), b.clone());
        Ok(b)
    }
}

pub fn page_url() -> String {
    format!("https://github.com/{REPO}/tree/{REF}/skill/artifact")
}

fn tarball_url() -> String {
    format!("https://codeload.github.com/{REPO}/tar.gz/refs/heads/{REF}")
}

fn tarball_prefix() -> String {
    format!("{}-{}/skill/artifact", REPO.rsplit('/').next().unwrap(), REF.replace('/', "-"))
}

/// 签发 Key 后给用户的接入提示词。
pub fn prompt(server: &str, key: &str, user: &str) -> String {
    let key = if key.is_empty() { "<在管理后台为你签发的 API Key>" } else { key };
    TEMPLATE
        .replace("{URL}", server)
        .replace("{KEY}", key)
        .replace("{USER}", user)
        .replace("{SKILL_TAR}", &tarball_url())
        .replace("{SKILL_PAGE}", &page_url())
        .replace("{SKILL_PREFIX}", &tarball_prefix())
}

const TEMPLATE: &str = r#"请帮我接入 Artifact 服务。接入后，你可以把网页、文档、报告、幻灯片和数据可视化发布成链接，我在浏览器里打开查看。

服务地址：{URL}
API Key：{KEY}
这个 Key 只用于第 3 步，不要写进技能目录或代码仓库，也不要在回复里重复它。

请按顺序完成：

1. 确定你的技能目录：pi 用 ~/.pi/agent/skills，Claude Code 用 ~/.claude/skills，Codex 用 ~/.codex/skills；其他 agent 按自己的文档确定。如果你没有技能机制，就用 ~/.artifact-skill，以后每次需要时先读其中的 SKILL.md。

2. 从 GitHub 下载技能（{SKILL_PAGE}），完成后会有 <技能目录>/artifact/SKILL.md：
   mkdir -p <技能目录> && curl -fsSL {SKILL_TAR} | tar -xz -C <技能目录> --strip-components=2 {SKILL_PREFIX}
   GitHub 无法访问时改用服务器上的同一份技能：curl -fsSL {URL}/skill.tar.gz | tar -xz -C <技能目录>

3. 保存凭据并验证（凭据写入 ~/.config/artifact/config.json，权限 600）：
   python3 <技能目录>/artifact/scripts/artifact.py setup --server {URL} --key {KEY}
   成功时会输出用户名、配额和用量。

4. 读一遍 <技能目录>/artifact/SKILL.md。以后我请你做网页、文档、报告、幻灯片或图表时，按其中的流程写好、检查、发布，然后把链接发给我。

完成后用一两句话告诉我：技能装在哪里，验证输出了什么。
"#;
