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
    vision::wire::{VisionEntry, VisionReference},
};
use diesel::prelude::*;
use sha2::{Digest, Sha256};

pub struct VisionStore {
    db: Db,
    /// 图片文件目录(如 `store/vision`)。
    dir: std::path::PathBuf,
    // Serialize file mutations for one hash without holding the shared SQLite connection.
    file_locks: [std::sync::Mutex<()>; super::constants::FILE_LOCK_COUNT],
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
        Ok(Self {
            db,
            dir,
            file_locks: std::array::from_fn(|_| std::sync::Mutex::new(())),
        })
    }

    fn lock_file(&self, hash: &str) -> std::sync::MutexGuard<'_, ()> {
        let prefix = hash
            .get(..2)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .unwrap_or(0);
        self.file_locks[usize::from(prefix) % self.file_locks.len()]
            .lock()
            .expect("vision file lock")
    }

    /// 落盘一张图片(按 hash 去重,已存在则跳过)并插入一条元数据记录。
    /// 写入失败只告警不阻断推理 —— 记录功能绝不能弄丢正常请求。
    /// 哈希、文件写和数据库操作都在阻塞区执行。
    pub fn record(&self, log: NewVisionLog<'_>) -> Option<String> {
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
        let result = crate::storage::db::blocking(|| {
            let hash = content_identity(data);
            let image_path = format!("{hash}.{}", extension_for(media_type));
            let path = self.dir.join(&image_path);
            let image_size = data.len() as i64;
            let created_at = unix_secs() as i64;
            let _file = self.lock_file(&hash);
            let written = path.is_file()
                || std::fs::write(&path, data)
                    .map_err(|e| {
                        crate::trace_warn!(
                            "vision",
                            "failed to write image file {}: {} — recording metadata only",
                            path.display(),
                            e
                        );
                    })
                    .is_ok();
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
                    vision_logs::content_hash.eq(&hash),
                    vision_logs::cache_hit.eq(cache_hit),
                    vision_logs::upstream_url.eq(upstream_url),
                ))
                .execute(&mut *c)
                .map(|_| written.then_some(hash))
        });
        result.unwrap_or_else(|error| {
            crate::trace_warn!("vision", "vision log insert: {}", error);
            None
        })
    }

    /// Fill in the tool arguments and final usage after streamed previews were persisted.
    pub(crate) fn finish_generation(&self, request_id: &str, arguments: &str) {
        if let Err(error) = crate::storage::db::blocking(|| {
            diesel::update(
                vision_logs::table
                    .filter(vision_logs::request_id.eq(request_id))
                    .filter(vision_logs::kind.eq("generation")),
            )
            .set(vision_logs::arguments.eq(arguments))
            .execute(&mut *self.db.lock())
        }) {
            crate::trace_warn!("vision", "cannot update generation metadata: {}", error);
        }
    }

    /// 按请求 ID 回填识图回答摘要。带图请求的响应里 text delta 通常是过渡语
    /// (agentic 工具调用轮)或完整回答(单轮识图);统一截断存储,仅诊断用。
    pub fn fill_answer_preview(&self, request_id: &str, answer: &str) {
        let preview: String = answer.chars().take(super::ANSWER_PREVIEW_CHARS).collect();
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
            self.db
                .read()
                .transaction::<_, diesel::result::Error, _>(|c| {
                    let total = count_query.count().get_result::<i64>(c)? as u64;
                    let items = query
                        .order(vision_logs::id.desc())
                        .limit(i64::from(page_size))
                        .offset(i64::from(page - 1) * i64::from(page_size))
                        .select(VisionEntry::as_select())
                        .load(c)?;
                    Ok(Page::new(items, total, page, page_size))
                })
                .map_err(|e| e.to_string())
        })
    }

    /// 查询某次生图请求(`request_id`)关联的参考图记录(`kind = "vision"`),
    /// 按写入顺序(id ASC)返回,与上传顺序一致。
    pub fn references_for_request(&self, request_id: &str) -> Result<Vec<VisionReference>, String> {
        if request_id.trim().is_empty() || request_id == "-" {
            return Ok(Vec::new());
        }
        crate::storage::db::blocking(|| {
            vision_logs::table
                .filter(vision_logs::request_id.eq(request_id))
                .filter(vision_logs::kind.eq("vision"))
                .order(vision_logs::id.asc())
                .select(VisionReference::as_select())
                .load::<VisionReference>(&mut *self.db.read())
                .map_err(|error| error.to_string())
        })
    }

    /// 按 content_hash 读取详情:最近一行元数据 + 图片 data URL。记录存在
    /// 但文件丢失时返回 `entry`(data_url 为 None),不冒充 404。
    pub fn detail_by_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<(VisionEntry, Option<String>)>, String> {
        self.image_by_hash(content_hash).map(|row| {
            row.map(|(entry, image)| {
                let data_url = image.map(|image| image.data_url());
                (entry, data_url)
            })
        })
    }

    pub(crate) fn image_by_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<(VisionEntry, Option<crate::core::image::ImageData>)>, String> {
        // 只接受 hex 字符,杜绝路径穿越(hash 永远由服务端生成)。
        if content_hash.is_empty() || !content_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid content hash".into());
        }
        crate::storage::db::blocking(|| {
            let Some((entry, image_path)) = vision_logs::table
                .filter(vision_logs::content_hash.eq(content_hash))
                .order(vision_logs::id.desc())
                .select((VisionEntry::as_select(), vision_logs::image_path))
                .first::<(VisionEntry, String)>(&mut *self.db.read())
                .optional()
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let path = self.dir.join(&image_path);
            let image = match std::fs::read(&path) {
                Ok(bytes) => Some(crate::core::image::ImageData {
                    media_type: entry.media_type.clone(),
                    bytes,
                }),
                Err(_) => {
                    crate::trace_warn!("vision", "image file missing: {}", path.display());
                    None
                }
            };
            Ok(Some((entry, image)))
        })
    }

    /// 删除一条记录;该 content_hash 的最后一行被删时连带删除图片文件。
    /// 文件删除在 DB 锁外进行,慢盘 / AV 扫描不堵其他 store 操作。
    pub fn delete(&self, id: i64) -> Result<bool, String> {
        crate::storage::db::blocking(|| {
            let row = vision_logs::table
                .find(id)
                .select((vision_logs::content_hash, vision_logs::image_path))
                .first::<(String, String)>(&mut *self.db.lock())
                .optional()
                .map_err(|error| error.to_string())?;
            let Some((hash, image_path)) = row else {
                return Ok(false);
            };
            let _file = self.lock_file(&hash);
            let mut conn = self.db.lock();
            let deleted = diesel::delete(vision_logs::table.find(id))
                .execute(&mut *conn)
                .map_err(|error| error.to_string())?;
            if deleted == 0 {
                return Ok(false);
            }
            let remaining: i64 = vision_logs::table
                .filter(vision_logs::content_hash.eq(&hash))
                .filter(vision_logs::image_path.eq(&image_path))
                .count()
                .get_result(&mut *conn)
                .map_err(|error| error.to_string())?;
            drop(conn);
            if remaining == 0 {
                let _ = std::fs::remove_file(self.dir.join(image_path));
            }
            Ok(true)
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/vision/store.rs"]
mod tests;
