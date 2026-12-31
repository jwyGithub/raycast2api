//! 代理延迟测量与出口详情查询。仅使用调用方指定的目标和代理。

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use super::ProxyInput;
use super::constants::EXIT_QUERY_TIMEOUT_LIMIT;
use crate::error::GatewayError;

#[derive(Serialize)]
pub struct ProxyProbeResult {
    pub latency_ms: i64,
    pub exit_ip: Option<String>,
    pub exit_location: Option<String>,
    pub exit_details: Option<serde_json::Value>,
    pub exit_error: Option<String>,
}

pub(super) struct ProxyExit {
    pub(super) ip: String,
    location: String,
    pub(super) details: serde_json::Value,
}

#[derive(Clone, Copy)]
pub(crate) struct ProbeTarget<'a> {
    pub url: &'a str,
    pub exit_url: &'a str,
    pub user_agent: &'a str,
}

impl ProbeTarget<'_> {
    /// 新建连接测量上游延迟，出口查询耗时不计入延迟，不回退直连。
    pub(crate) async fn probe(
        self,
        input: &ProxyInput,
        id: &str,
        timeout: Duration,
    ) -> Result<ProxyProbeResult, GatewayError> {
        let Self {
            url,
            exit_url,
            user_agent,
        } = self;
        let request_id = crate::log::context::current_request_id();
        crate::trace_info!(
            "proxy-test",
            "test started proxy={} type={} host={}:{} upstream={} timeout={}ms",
            id,
            input.kind,
            input.host,
            input.port,
            url,
            timeout.as_millis()
        );
        let client = input
            .client(timeout, super::Transport::ChatFetch)
            .inspect_err(|error| {
                crate::trace_warn!(
                    "proxy-test",
                    "test client build failed proxy={} error={}",
                    id,
                    error
                );
            })?;
        let started = std::time::Instant::now();
        let response = client
            .post(url)
            .header("User-Agent", user_agent)
            .json(&serde_json::json!({}))
            .timeout(timeout)
            .send()
            .await
            .map_err(|error| {
                crate::trace_warn!(
                    "proxy-test",
                    "test request failed proxy={} elapsed={}ms is_timeout={} is_connect={} error={}",
                    id,
                    started.elapsed().as_millis(),
                    error.is_timeout(),
                    error.is_connect(),
                    crate::error::error_chain(&error)
                );
                GatewayError::Upstream {
                    status: 502,
                    message: "代理测试连接失败或超时".into(),
                }
            })?;
        let status = response.status().as_u16();
        let latency_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        if request_id != "-" {
            crate::log::context::record_channel(&request_id, id);
        }
        crate::trace_info!(
            "proxy-test",
            "upstream response received proxy={} status={} latency={}ms",
            id,
            status,
            latency_ms
        );
        // 未提供账号凭据，400/401/405/422 属于预期响应。
        if !(response.status().is_success() || matches!(status, 400 | 401 | 405 | 422)) {
            crate::trace_warn!(
                "proxy-test",
                "unexpected response status proxy={} status={}",
                id,
                status
            );
            return Err(GatewayError::Upstream {
                status: 502,
                message: format!("代理测试失败：HTTP {status}"),
            });
        }
        drop(response);
        let (exit_ip, exit_location, exit_details, exit_error) =
            match query_exit(&client, id, timeout, exit_url).await {
                Ok(exit) => (Some(exit.ip), Some(exit.location), Some(exit.details), None),
                Err(error) => {
                    crate::trace_warn!(
                        "proxy-test",
                        "exit query failed proxy={} error={}",
                        id,
                        error
                    );
                    (None, None, None, Some(error.to_string()))
                }
            };
        Ok(ProxyProbeResult {
            latency_ms,
            exit_ip,
            exit_location,
            exit_details,
            exit_error,
        })
    }
}

pub(super) async fn query_exit(
    client: &Client,
    id: &str,
    timeout: Duration,
    url: &str,
) -> Result<ProxyExit, GatewayError> {
    crate::trace_info!(
        "proxy-test",
        "exit query started proxy={} exit_api={}",
        id,
        url
    );
    let response = client
        .get(url)
        .query(&[("lang", "zh-CN")])
        .timeout(timeout.min(EXIT_QUERY_TIMEOUT_LIMIT))
        .send()
        .await
        .map_err(|_| GatewayError::Upstream {
            status: 502,
            message: "出口查询连接失败或超时".into(),
        })?;
    if !response.status().is_success() {
        return Err(GatewayError::Upstream {
            status: 502,
            message: if response.status().as_u16() == 429 {
                "出口查询被限流，请稍后重试".into()
            } else {
                format!("出口查询失败：HTTP {}", response.status().as_u16())
            },
        });
    }
    #[derive(Deserialize)]
    struct IpApiResponse {
        status: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        country: String,
        #[serde(default, rename = "regionName")]
        region: String,
        #[serde(default)]
        city: String,
    }
    let details =
        response
            .json::<serde_json::Value>()
            .await
            .map_err(|_| GatewayError::Upstream {
                status: 502,
                message: "出口查询响应格式无效".into(),
            })?;
    let data = serde_json::from_value::<IpApiResponse>(details.clone()).map_err(|_| {
        GatewayError::Upstream {
            status: 502,
            message: "出口查询响应格式无效".into(),
        }
    })?;
    if data.status != "success" {
        return Err(GatewayError::Upstream {
            status: 502,
            message: "出口查询返回失败".into(),
        });
    }
    let ip = data
        .query
        .parse::<std::net::IpAddr>()
        .map_err(|_| GatewayError::Upstream {
            status: 502,
            message: "出口查询未返回有效 IP".into(),
        })?
        .to_string();
    let mut parts = Vec::new();
    for part in [&data.country, &data.region, &data.city] {
        let part = part.trim();
        if !part.is_empty() && !parts.contains(&part) {
            parts.push(part);
        }
    }
    let location = if parts.is_empty() {
        "未知地区".into()
    } else {
        parts.join(" / ")
    };
    crate::trace_info!(
        "proxy-test",
        "exit query completed proxy={} exit_ip={} exit_location={}",
        id,
        ip,
        location
    );
    Ok(ProxyExit {
        ip,
        location,
        details,
    })
}
