//! Vision 日志存储:vision_logs 表的写入、查询、删除,以及图片文件的落盘与读取。
//!
//! 文件布局:`{dir}/{content_hash}.{ext}`,content_hash 是图片字节的 sha256
//! 截断 hex —— 与 fileId 缓存 `inline_identity` 采用同样的"按内容哈希定身份"
//! 思路,但编码不同(那边带 `inline:` 前缀 + 全长 base64),两个值不可互换。
//! 同一张图(识图多轮、多行记录)只落一次盘;删除按 content_hash 计数引用,
//! 引用归零才删文件。
use crate::{
    core::page::Page,
    storage::{db::Db, schema::vision_logs},
    util::unix_secs,
    vision::wire::VisionEntry,
};
use diesel::prelude::*;
use sha2::{Digest, Sha256};

pub struct VisionStore {
    db: Db,
    /// 图片文件目录(如 `store/vision`)。
    dir: std::path::PathBuf,
}

/// 待记录的图片及其请求元数据。
pub struct NewVisionLog<'a> {
    pub request_id: &'a str,
    pub account_email: &'a str,
    pub requested_model: Option<&'a str>,
    pub upstream_model: Option<&'a str>,
    pub kind: &'a str,
    pub arguments: Option<&'a str>,
    pub media_type: &'a str,
    pub data: &'a [u8],
    /// 识图:本轮是否命中 fileId 缓存(未重新上传)。生图恒为 false。
    pub cache_hit: bool,
    /// 生图:上游返回的原始图片 URL(下载前),来源可溯;识图为 None。
    pub upstream_url: Option<&'a str>,
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS vision_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    account_email TEXT NOT NULL,
    requested_model TEXT,
    upstream_model TEXT,
    kind TEXT NOT NULL CHECK(kind IN ('vision', 'generation')),
    arguments TEXT,
    media_type TEXT NOT NULL,
    image_path TEXT NOT NULL,
    image_size INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    cache_hit BOOLEAN NOT NULL DEFAULT 0,
    answer_preview TEXT,
    upstream_url TEXT
);
CREATE INDEX IF NOT EXISTS idx_vision_logs_created ON vision_logs(created_at, id);
CREATE INDEX IF NOT EXISTS idx_vision_logs_request ON vision_logs(request_id);
CREATE INDEX IF NOT EXISTS idx_vision_logs_account ON vision_logs(account_email, created_at);
CREATE INDEX IF NOT EXISTS idx_vision_logs_kind ON vision_logs(kind, created_at);
CREATE INDEX IF NOT EXISTS idx_vision_logs_hash ON vision_logs(content_hash);";

/// media_type → 文件扩展名;未知类型落 `.bin`,内容仍然可看。
fn extension_for(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "bin",
    }
}

/// 图片字节的身份 hash:sha256 截断 16 字节的 hex。与 fileId 缓存的
/// `inline_identity` 思路相同(按内容定身份)但编码不同,不可互换。
pub fn content_identity(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    // 16 字节 hex 足够防碰撞,路径更短。
    hex::encode(&digest[..16])
}

impl VisionStore {
    pub fn new(db: Db, dir: std::path::PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create vision dir '{}': {e}", dir.display()))?;
        crate::storage::db::blocking(|| {
            use diesel::connection::SimpleConnection;
            {
                let mut c = db.lock();
                c.batch_execute(SCHEMA)
                    .map_err(|e| format!("create vision_logs table: {e}"))?;
                // 旧库补列:cache_hit 带 DEFAULT(历史行视为非缓存命中),
                // answer_preview 可空;upstream_url 是生图上游原始图片地址
                // (识图恒为 NULL)。
                for (column, ddl) in [
                    (
                        "cache_hit",
                        "ALTER TABLE vision_logs ADD COLUMN cache_hit BOOLEAN NOT NULL DEFAULT 0",
                    ),
                    (
                        "answer_preview",
                        "ALTER TABLE vision_logs ADD COLUMN answer_preview TEXT",
                    ),
                    (
                        "upstream_url",
                        "ALTER TABLE vision_logs ADD COLUMN upstream_url TEXT",
                    ),
                ] {
                    let check = diesel::select(
                        diesel::dsl::sql::<diesel::sql_types::Bool>(
                            "EXISTS (SELECT 1 FROM pragma_table_info('vision_logs') WHERE name = ",
                        )
                        .bind::<diesel::sql_types::Text, _>(column)
                        .sql(")"),
                    )
                    .get_result::<bool>(&mut *c);
                    // pragma 查询失败(或列缺失)都尝试加列;"duplicate column"
                    // 视为成功 —— 比"检查失败就跳过"安全:跳过会让该列永久
                    // 缺失,查询/写入全部撞 "no such column" 且只有 trace_warn。
                    let exists = match check {
                        Ok(exists) => exists,
                        Err(check_error) => {
                            crate::trace_warn!(
                                "vision",
                                "column check for vision_logs.{column} failed, attempting ALTER anyway: {}",
                                check_error
                            );
                            false
                        }
                    };
                    if !exists {
                        match c.batch_execute(ddl) {
                            Ok(()) => {}
                            // 并发启动或检查误报:列已在,目标状态达成。
                            Err(e) if e.to_string().contains("duplicate column name") => {}
                            Err(e) => return Err(format!("add vision_logs.{column}: {e}")),
                        }
                    }
                }
            }
            Ok::<_, String>(())
        })?;
        Ok(Self { db, dir })
    }

    /// 落盘一张图片(按 hash 去重,已存在则跳过)并插入一条元数据记录。
    /// 写入失败只告警不阻断推理 —— 记录功能绝不能弄丢正常请求。
    /// 哈希与文件写最大 20 MiB,整体放 `blocking`,不占 async worker。
    pub fn record(&self, log: NewVisionLog<'_>) {
        let NewVisionLog {
            request_id,
            account_email,
            requested_model,
            upstream_model,
            kind,
            arguments,
            media_type,
            data,
            cache_hit,
            upstream_url,
        } = log;
        let hash = content_identity(data);
        let file_name = format!("{hash}.{}", extension_for(media_type));
        let path = self.dir.join(&file_name);
        let image_path = file_name.clone();
        let image_size = data.len() as i64;
        let created_at = unix_secs() as i64;
        let request_id = request_id.to_string();
        let account_email = account_email.to_string();
        let requested_model = requested_model.map(str::to_owned);
        let upstream_model = upstream_model.map(str::to_owned);
        let kind = kind.to_string();
        let arguments = arguments.map(str::to_owned);
        let upstream_url = upstream_url.map(str::to_owned);
        let media_type = media_type.to_string();
        let data = data.to_vec();
        let result = crate::storage::db::blocking(|| {
            if !path.exists()
                && let Err(e) = std::fs::write(&path, &data)
            {
                crate::trace_warn!(
                    "vision",
                    "failed to write image file {}: {} — recording metadata only",
                    path.display(),
                    e
                );
            }
            let mut c = self.db.lock();
            diesel::insert_into(vision_logs::table)
                .values((
                    vision_logs::request_id.eq(request_id),
                    vision_logs::created_at.eq(created_at),
                    vision_logs::account_email.eq(account_email),
                    vision_logs::requested_model.eq(requested_model),
                    vision_logs::upstream_model.eq(upstream_model),
                    vision_logs::kind.eq(kind),
                    vision_logs::arguments.eq(arguments),
                    vision_logs::media_type.eq(media_type),
                    vision_logs::image_path.eq(image_path),
                    vision_logs::image_size.eq(image_size),
                    vision_logs::content_hash.eq(hash),
                    vision_logs::cache_hit.eq(cache_hit),
                    vision_logs::upstream_url.eq(upstream_url),
                ))
                .execute(&mut *c)
        });
        if let Err(e) = result {
            crate::trace_warn!("vision", "vision log insert: {}", e);
        }
    }

    /// 按请求 ID 回填识图回答摘要。带图请求的响应里 text delta 通常是过渡语
    /// (agentic 工具调用轮)或完整回答(单轮识图);统一截断存储,仅诊断用。
    pub fn fill_answer_preview(&self, request_id: &str, answer: &str) {
        const PREVIEW_MAX_CHARS: usize = 500;
        let preview: String = answer.chars().take(PREVIEW_MAX_CHARS).collect();
        if preview.trim().is_empty() {
            return;
        }
        let result = crate::storage::db::blocking(|| {
            let mut c = self.db.lock();
            diesel::update(
                vision_logs::table
                    .filter(vision_logs::request_id.eq(request_id))
                    .filter(vision_logs::kind.eq("vision")),
            )
            .set(vision_logs::answer_preview.eq(Some(preview)))
            .execute(&mut *c)
        });
        if let Err(e) = result {
            crate::trace_warn!("vision", "vision answer preview ({request_id}): {}", e);
        }
    }

    pub fn list(
        &self,
        (page, page_size): (u32, u32),
        kind: Option<&str>,
        account_email: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<Page<VisionEntry>, String> {
        crate::storage::db::blocking(|| {
            if page == 0 || page_size == 0 {
                return Err("page and page_size must be positive".into());
            }
            let mut c = self.db.lock();
            let mut query = vision_logs::table.into_boxed::<diesel::sqlite::Sqlite>();
            let mut count_query = vision_logs::table.into_boxed::<diesel::sqlite::Sqlite>();
            if let Some(kind) = kind.filter(|k| !k.trim().is_empty()) {
                query = query.filter(vision_logs::kind.eq(kind));
                count_query = count_query.filter(vision_logs::kind.eq(kind));
            }
            if let Some(email) = account_email.filter(|e| !e.trim().is_empty()) {
                query = query.filter(vision_logs::account_email.eq(email));
                count_query = count_query.filter(vision_logs::account_email.eq(email));
            }
            if let Some(request_id) = request_id.filter(|id| !id.trim().is_empty()) {
                query = query.filter(vision_logs::request_id.eq(request_id));
                count_query = count_query.filter(vision_logs::request_id.eq(request_id));
            }
            let total = count_query
                .count()
                .get_result::<i64>(&mut *c)
                .map_err(|e| e.to_string())? as u64;
            let items = query
                .order(vision_logs::id.desc())
                .limit(i64::from(page_size))
                .offset(i64::from(page - 1) * i64::from(page_size))
                .select(VisionEntry::as_select())
                .load(&mut *c)
                .map_err(|e| e.to_string())?;
            Ok(Page::new(items, total, page, page_size))
        })
    }

    /// 按 content_hash 读取详情:最近一行元数据 + 图片 data URL。记录存在
    /// 但文件丢失时返回 `entry`(data_url 为 None),不冒充 404。
    pub fn detail_by_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<(VisionEntry, Option<String>)>, String> {
        // 只接受 hex 字符,杜绝路径穿越(hash 永远由服务端生成)。
        if content_hash.is_empty() || !content_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid content hash".into());
        }
        crate::storage::db::blocking(|| {
            let mut c = self.db.lock();
            let Some((entry, image_path)) = vision_logs::table
                .filter(vision_logs::content_hash.eq(content_hash))
                .order(vision_logs::id.desc())
                .select((VisionEntry::as_select(), vision_logs::image_path))
                .first::<(VisionEntry, String)>(&mut *c)
                .ok()
            else {
                return Ok(None);
            };
            let path = self.dir.join(&image_path);
            let data_url = match std::fs::read(&path) {
                Ok(data) => {
                    use base64::Engine;
                    Some(format!(
                        "data:{};base64,{}",
                        entry.media_type,
                        base64::engine::general_purpose::STANDARD.encode(data)
                    ))
                }
                Err(_) => {
                    crate::trace_warn!("vision", "image file missing: {}", path.display());
                    None
                }
            };
            Ok(Some((entry, data_url)))
        })
    }

    /// 删除一条记录;该 content_hash 的最后一行被删时连带删除图片文件。
    /// 文件删除在 DB 锁外进行,慢盘 / AV 扫描不堵其他 store 操作。
    pub fn delete(&self, id: i64) -> Result<bool, String> {
        // 锁内只做 SQL,返回 (deleted, 待删文件路径);锁外再动文件系统。
        let outcome: Result<(bool, Option<String>), String> = crate::storage::db::blocking(|| {
            let mut c = self.db.lock();
            // 先取行的 hash,再删行;删行后如果同 hash 已无其他行,标记删文件。
            let hash: Option<(String, String)> = vision_logs::table
                .filter(vision_logs::id.eq(id))
                .select((vision_logs::content_hash, vision_logs::image_path))
                .first(&mut *c)
                .ok();
            let Some((hash, image_path)) = hash else {
                return Ok((false, None));
            };
            let deleted = diesel::delete(vision_logs::table.filter(vision_logs::id.eq(id)))
                .execute(&mut *c)
                .map_err(|e| e.to_string())?;
            let orphan = if deleted > 0 {
                let remaining: i64 = vision_logs::table
                    .filter(vision_logs::content_hash.eq(&hash))
                    .count()
                    .get_result(&mut *c)
                    .map_err(|e| e.to_string())?;
                (remaining == 0).then_some(image_path)
            } else {
                None
            };
            Ok((deleted > 0, orphan))
        });
        let (deleted, orphan) = outcome?;
        if let Some(image_path) = orphan {
            // 文件名在落盘时已确定,直接按记录里的路径删。
            let _ = std::fs::remove_file(self.dir.join(image_path));
        }
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> VisionStore {
        let dir = std::env::temp_dir().join(format!(
            "r2a-vision-test-{}/{}",
            std::process::id(),
            unix_secs()
        ));
        VisionStore::new(crate::storage::db::Db::open(":memory:").unwrap(), dir).unwrap()
    }

    #[test]
    fn record_dedupes_file_and_lists_entries() {
        let s = store();
        let png = b"fake-png-bytes";
        s.record(NewVisionLog {
            request_id: "req-1",
            account_email: "a@x.com",
            requested_model: Some("gpt-4o"),
            upstream_model: Some("up-1"),
            kind: "vision",
            arguments: None,
            media_type: "image/png",
            data: png,
            cache_hit: true,
            upstream_url: None,
        });
        s.record(NewVisionLog {
            request_id: "req-2",
            account_email: "b@y.com",
            requested_model: Some("gpt-4o"),
            upstream_model: Some("up-1"),
            kind: "generation",
            arguments: Some(r#"{"prompt":"cat"}"#),
            media_type: "image/png",
            data: png,
            cache_hit: false,
            upstream_url: Some("https://ai-images.raycast.com/gpt-image-2.6-sunburst/x.png"),
        });

        let page = s.list((1, 10), None, None, None).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items[0].kind, "generation");
        assert_eq!(
            page.items[0].arguments.as_deref(),
            Some(r#"{"prompt":"cat"}"#)
        );
        assert!(!page.items[0].cache_hit && page.items[1].cache_hit);
        // upstream_url 往返:生图行带 URL,识图行为 NULL。
        assert_eq!(
            page.items[0].upstream_url.as_deref(),
            Some("https://ai-images.raycast.com/gpt-image-2.6-sunburst/x.png")
        );
        assert_eq!(page.items[1].upstream_url, None);
        // 同一图片只落一个文件。
        let hash = &page.items[0].content_hash;
        assert_eq!(&page.items[1].content_hash, hash);
        assert!(s.dir.join(format!("{hash}.png")).exists());

        let page = s.list((1, 10), Some("vision"), None, None).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].account_email, "a@x.com");
    }

    #[test]
    fn detail_by_hash_roundtrip_and_missing_file() {
        let s = store();
        s.record(NewVisionLog {
            request_id: "req-1",
            account_email: "a@x.com",
            requested_model: None,
            upstream_model: None,
            kind: "vision",
            arguments: None,
            media_type: "image/png",
            data: b"hello",
            cache_hit: false,
            upstream_url: None,
        });
        let page = s.list((1, 10), None, None, None).unwrap();
        let hash = page.items[0].content_hash.clone();
        let (entry, data_url) = s.detail_by_hash(&hash).unwrap().unwrap();
        assert_eq!(entry.media_type, "image/png");
        assert!(data_url.unwrap().starts_with("data:image/png;base64,"));

        // 文件被外部删除:记录仍在,data_url 为 None。
        std::fs::remove_file(s.dir.join(format!("{hash}.png"))).unwrap();
        let (entry, data_url) = s.detail_by_hash(&hash).unwrap().unwrap();
        assert_eq!(entry.media_type, "image/png");
        assert!(data_url.is_none());
        assert!(s.detail_by_hash("../../etc/passwd").is_err());
        assert!(s.detail_by_hash("deadbeef").unwrap().is_none());
    }

    #[test]
    fn delete_removes_row_then_file_when_last_reference_goes() {
        let s = store();
        for request_id in ["req-1", "req-2"] {
            s.record(NewVisionLog {
                request_id,
                account_email: "a@x.com",
                requested_model: None,
                upstream_model: None,
                kind: "vision",
                arguments: None,
                media_type: "image/png",
                data: b"same",
                cache_hit: false,
                upstream_url: None,
            });
        }
        let page = s.list((1, 10), None, None, None).unwrap();
        let (first, second) = (page.items[0].id, page.items[1].id);
        let hash = page.items[0].content_hash.clone();

        assert!(s.delete(first).unwrap());
        // 还有一行引用同一文件:文件保留。
        assert!(s.dir.join(format!("{hash}.png")).exists());
        assert!(!s.delete(first).unwrap());
        assert!(s.delete(second).unwrap());
        // 引用归零:文件删除。
        assert!(!s.dir.join(format!("{hash}.png")).exists());
    }
}
