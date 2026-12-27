//! 出口地区解析 —— chat 请求 `locale` / `<user-preferences>` 块的来源。
//!
//! 真客户端的 locale/timezone 来自运行机器的系统区域与本地时区;网关扮演
//! 的是"某台机器",这两个值必须与出口 IP 的地理一致,否则 locale/
//! timezone/IP 三者交叉就是异常信号。**不提供手动配置**:运行环境即身份,
//! 排除配置与运行之间的差异性。
//!
//! dev 网关是**账号级代理**:选号发生在请求体构建之后,所以解析挂在
//! dispatcher 的 `for_account` 之后——direct 账号经直连探测,代理账号经
//! 该账号自己的代理探测(`ip-api.com/json`,免费无 key,响应自带 IANA
//! timezone),结果按**账号代理 id** 缓存 `EGRESS_CACHE_TTL`:
//!
//! 同一出口共享一次探测，不同出口可并行。等待和探测共用超时预算，失败时回落到本机地区。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::time::timeout_at;

const MAX_PROBES: usize = 4;
const EGRESS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// 探测失败后的负缓存时长:期间不再重试,直接走兜底。
const PROBE_FAILURE_TTL: Duration = Duration::from_secs(60);

/// 单次探测超时(请求路径上,必须小)。它同时是探测客户端的连接超时。
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 直连探测使用的 HTTP 客户端,构造 [`EgressResolver`] 时传入。
///
/// 探测必须是真的直连:显式 `no_proxy`,不被 `HTTP_PROXY` 等环境变量接管,
/// 否则"直连探测"报告的是代理的出口。ip-api 只提供 HTTP,不需要 h2,所以
/// 固定用 HTTP/1.1。连接超时和单个请求的总超时都是 `PROBE_TIMEOUT`,一次
/// 探测无论卡在哪一步都不会超过这个时间。
pub fn probe_client() -> reqwest::Client {
    reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .connect_timeout(PROBE_TIMEOUT)
        .build()
        .expect("failed to build the egress probe client")
}

/// 一次探测得到的地区身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub locale: String,
    pub timezone: String,
}

struct CacheEntry {
    region: Region,
    expires: Instant,
}

/// 运行期出口地区解析器。`AppState` 持有,dispatcher 选号后调用
/// [`Self::resolve_for`]。
pub struct EgressResolver {
    /// direct 探测客户端(代理账号传该账号自己的代理客户端)。
    direct_probe_client: reqwest::Client,
    cache: Mutex<HashMap<String, Arc<AsyncMutex<Option<CacheEntry>>>>>,
    probe_slots: Semaphore,
    /// 本机身份(direct 探测失败的兜底)。
    machine: Region,
}

impl EgressResolver {
    /// 构造解析器。`machine` 是 direct 探测失败的兜底身份(启动时读本机
    /// 区域)。
    pub fn new(direct_probe_client: reqwest::Client, machine: Region) -> Self {
        Self {
            direct_probe_client,
            cache: Mutex::new(HashMap::new()),
            probe_slots: Semaphore::new(MAX_PROBES),
            machine,
        }
    }

    /// 本机地理身份(请求体构建时的占位;探测失败时的兜底)。
    pub fn machine_identity(&self) -> Region {
        self.machine.clone()
    }

    /// 解析**当前账号出口**的地区身份。`cache_key` 是账号代理 id(或
    /// `"direct"`),各出口缓存互不污染。`proxy_client` 为代理账号的代理
    /// 客户端;探测最多 `PROBE_TIMEOUT`。
    pub async fn resolve_for(
        &self,
        cache_key: &str,
        proxy_client: Option<&reqwest::Client>,
    ) -> Region {
        let deadline = tokio::time::Instant::now() + PROBE_TIMEOUT;
        let slot = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            match cache.get(cache_key) {
                Some(slot) => slot.clone(),
                None => cache.entry(cache_key.to_owned()).or_default().clone(),
            }
        };
        // 同出口先等在途结果，只有真正发起探测的请求占全局名额。
        let Ok(mut entry) = timeout_at(deadline, slot.lock()).await else {
            return self.machine_identity();
        };
        if let Some(hit) = entry.as_ref().filter(|hit| hit.expires > Instant::now()) {
            return hit.region.clone();
        }
        let started = Instant::now();
        let result = timeout_at(deadline, async {
            let _permit = self.probe_slots.acquire().await.ok()?;
            self.probe(proxy_client).await
        })
        .await
        .ok()
        .flatten();
        let (region, ttl) = match result {
            Some(region) => {
                crate::trace_info!(
                    "geo",
                    "egress probed channel={} locale={} tz={} elapsed={}ms",
                    cache_key,
                    region.locale,
                    region.timezone,
                    started.elapsed().as_millis(),
                );
                (region, EGRESS_CACHE_TTL)
            }
            None => {
                crate::trace_warn!(
                    "geo",
                    "egress probe failed channel={} elapsed={}ms; using machine fallback",
                    cache_key,
                    started.elapsed().as_millis(),
                );
                (self.machine_identity(), PROBE_FAILURE_TTL)
            }
        };
        *entry = Some(CacheEntry {
            region: region.clone(),
            expires: Instant::now() + ttl,
        });
        region
    }

    /// 经探测客户端查询 ip-api;失败返回 None。免费档仅提供 HTTP,不做
    /// 敏感数据传输;返回值只影响声明的 locale/timezone。
    async fn probe(&self, proxy_client: Option<&reqwest::Client>) -> Option<Region> {
        #[derive(serde::Deserialize)]
        struct Reply {
            #[serde(rename = "countryCode")]
            country_code: Option<String>,
            #[serde(rename = "timezone")]
            timezone: Option<String>,
        }
        let client = proxy_client.unwrap_or(&self.direct_probe_client);
        let reply: Reply = client
            .get("http://ip-api.com/json?fields=countryCode,timezone")
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let timezone = reply.timezone.filter(|t| !t.trim().is_empty());
        let country = reply.country_code.filter(|c| c.len() == 2);
        match (country.as_deref(), timezone) {
            (Some(code), Some(tz)) => Some(Region {
                locale: country_identity(code).locale,
                timezone: tz,
            }),
            (Some(code), None) => Some(country_identity(code)),
            _ => None,
        }
    }
}

/// 常见国家/地区 → (BCP47 locale, IANA timezone)。覆盖主流住宅代理
/// 出口国;未收录国家回落 `en-US` / `UTC`。时区取该国主体时区。
pub fn country_identity(code: &str) -> Region {
    let (locale, timezone) = match code {
        "US" => ("en-US", "America/New_York"),
        "GB" => ("en-GB", "Europe/London"),
        "CA" => ("en-CA", "America/Toronto"),
        "AU" => ("en-AU", "Australia/Sydney"),
        "NZ" => ("en-NZ", "Pacific/Auckland"),
        "IE" => ("en-IE", "Europe/Dublin"),
        "DE" => ("de-DE", "Europe/Berlin"),
        "FR" => ("fr-FR", "Europe/Paris"),
        "ES" => ("es-ES", "Europe/Madrid"),
        "IT" => ("it-IT", "Europe/Rome"),
        "NL" => ("nl-NL", "Europe/Amsterdam"),
        "BE" => ("nl-BE", "Europe/Brussels"),
        "AT" => ("de-AT", "Europe/Vienna"),
        "CH" => ("de-CH", "Europe/Zurich"),
        "SE" => ("sv-SE", "Europe/Stockholm"),
        "NO" => ("nb-NO", "Europe/Oslo"),
        "DK" => ("da-DK", "Europe/Copenhagen"),
        "FI" => ("fi-FI", "Europe/Helsinki"),
        "PL" => ("pl-PL", "Europe/Warsaw"),
        "PT" => ("pt-PT", "Europe/Lisbon"),
        "CZ" => ("cs-CZ", "Europe/Prague"),
        "RO" => ("ro-RO", "Europe/Bucharest"),
        "GR" => ("el-GR", "Europe/Athens"),
        "TR" => ("tr-TR", "Europe/Istanbul"),
        "UA" => ("uk-UA", "Europe/Kyiv"),
        "JP" => ("ja-JP", "Asia/Tokyo"),
        "KR" => ("ko-KR", "Asia/Seoul"),
        "CN" => ("zh-CN", "Asia/Shanghai"),
        "HK" => ("zh-HK", "Asia/Hong_Kong"),
        "TW" => ("zh-TW", "Asia/Taipei"),
        "SG" => ("en-SG", "Asia/Singapore"),
        "MY" => ("ms-MY", "Asia/Kuala_Lumpur"),
        "TH" => ("th-TH", "Asia/Bangkok"),
        "VN" => ("vi-VN", "Asia/Ho_Chi_Minh"),
        "PH" => ("en-PH", "Asia/Manila"),
        "ID" => ("id-ID", "Asia/Jakarta"),
        "IN" => ("en-IN", "Asia/Kolkata"),
        "AE" => ("ar-AE", "Asia/Dubai"),
        "SA" => ("ar-SA", "Asia/Riyadh"),
        "IL" => ("he-IL", "Asia/Jerusalem"),
        "BR" => ("pt-BR", "America/Sao_Paulo"),
        "MX" => ("es-MX", "America/Mexico_City"),
        "AR" => ("es-AR", "America/Argentina/Buenos_Aires"),
        "CL" => ("es-CL", "America/Santiago"),
        "CO" => ("es-CO", "America/Bogota"),
        "ZA" => ("en-ZA", "Africa/Johannesburg"),
        _ => ("en-US", "UTC"),
    };
    Region {
        locale: locale.to_string(),
        timezone: timezone.to_string(),
    }
}

/// 启动时读本机身份(direct 模式主身份 + 探测失败兜底)。
pub fn machine_region() -> Region {
    region_from_system(
        sys_locale::get_locale(),
        iana_time_zone::get_timezone().ok(),
    )
}

fn region_from_system(locale: Option<String>, timezone: Option<String>) -> Region {
    // C 和 POSIX 不提供语言偏好，沿用未设置 locale 时的默认值。
    let locale = locale
        .as_deref()
        .and_then(|raw| raw.split(['.', '@']).next())
        .map(str::trim)
        .filter(|value| !matches!(*value, "" | "C" | "POSIX"))
        .unwrap_or("zh-CN")
        .replace('_', "-");
    let timezone = timezone
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Asia/Shanghai".to_string());
    Region { locale, timezone }
}

/// 集成测试用的固定地区身份(双显式语义不再存在,但测试需要确定性的
/// locale/timezone 断言值;探测在测试环境不可用,直接给定)。
pub fn test_region() -> Region {
    Region {
        locale: "zh-CN".to_string(),
        timezone: "Asia/Shanghai".to_string(),
    }
}

/// 同上,英文/纽约变体(user-preferences 替换断言用不同值区分新旧)。
pub fn test_region_en() -> Region {
    Region {
        locale: "en-US".to_string(),
        timezone: "America/New_York".to_string(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/geo.rs"]
mod tests;
