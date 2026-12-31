//! [`EgressResolver`] 在选号后按实际出口解析对话所用的语言和时区。
//! 同一出口共享一次探测，不同出口可并行。每个代理 ID 只保留一份结果，
//! 配置版本变化或缓存过期后重新查询。等待和探测共用超时预算，失败时回落到本机地区。

mod constants;

pub(crate) use constants::IP_API_JSON_URL;
use constants::{EGRESS_CACHE_TTL, MAX_PROBES, PROBE_FAILURE_TTL};
pub use constants::{PROBE_TIMEOUT, PROBE_TIMEOUT_SECS};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::time::timeout_at;

/// 一次探测得到的地区身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub locale: String,
    pub timezone: String,
}

struct CacheEntry {
    revision: Option<String>,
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
        self.resolve_versioned(cache_key, None, proxy_client).await
    }

    pub(crate) async fn resolve_versioned(
        &self,
        cache_key: &str,
        revision: Option<&str>,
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
        if let Some(hit) = entry
            .as_ref()
            .filter(|hit| hit.revision.as_deref() == revision && hit.expires > Instant::now())
        {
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
            revision: revision.map(str::to_owned),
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
            .get(format!("{IP_API_JSON_URL}?fields=countryCode,timezone"))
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
#[path = "../../tests/unit/geo.rs"]
mod tests;
