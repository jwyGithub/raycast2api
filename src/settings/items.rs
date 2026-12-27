//! 可在控制台管理的配置项登记表,以及保存的值如何生成实际生效的 [`RuntimeConfig`]。

use std::collections::BTreeMap;

use crate::config::{DEFAULT_UPSTREAM_TIMEOUT_SECS, RuntimeConfig};
use crate::error::GatewayError;

use super::wire::{Group, Item, Value};

const RULE_DESC: &str = "发往 Raycast 的请求体中命中的内容会被替换；替换内容留空则删除命中的内容。";

/// 页面上的一组配置(一张卡片)。
struct GroupDefinition {
    title: &'static str,
    key: &'static str,
    /// 有值表示这一组的配置项由控制台动态增删(卡片右上角有"添加"按钮,每一行
    /// 可以删除),而不是下面登记好的固定几项。配置项的 key 是 `key_prefix` 加序号,
    /// 库里只保存控制台添加过的项,数量不设上限。
    dynamic: Option<DynamicGroup>,
}

/// 可以在控制台追加配置项的分组。每一项是一对文本( [`Kind::Pair`] ),生效的
/// 方式见 [`with_saved_values`]。
struct DynamicGroup {
    key_prefix: &'static str,
    /// 新增一行的标题;页面在后面接上序号。
    item_title: &'static str,
    item_desc: &'static str,
}

/// 页面上的分组,按顺序排列。
const GROUPS: &[GroupDefinition] = &[
    GroupDefinition {
        title: "全局设置",
        key: "global_setting",
        dynamic: None,
    },
    GroupDefinition {
        title: "规则替换",
        key: "rule_replacement",
        dynamic: Some(DynamicGroup {
            key_prefix: "rule_",
            item_title: "规则",
            item_desc: RULE_DESC,
        }),
    },
];

/// 配置项的控件类型,同时决定它的值的形状和库中的存放形式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 一个输入框,值是一段文本:接口上是 JSON 字符串,库里原样存放。
    Input,
    /// 一组两个输入框 [请求体内容, 替换内容]:接口上是两个字符串的数组,
    /// 库里存 JSON 数组。
    Pair,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Input => "INPUT",
            Self::Pair => "INPUT_GROUP",
        }
    }

    /// 库中存放的文本还原成值。
    fn decode(self, stored: &str) -> Result<Value, GatewayError> {
        match self {
            Self::Input => Ok(Value::Text(stored.to_owned())),
            Self::Pair => serde_json::from_str(stored).map_err(|_| malformed()),
        }
    }

    /// 值存进库里的文本。
    fn encode(self, value: &Value) -> Result<String, GatewayError> {
        match (self, value) {
            (Self::Input, Value::Text(text)) => Ok(text.clone()),
            (Self::Pair, Value::Pair(..)) => serde_json::to_string(value).map_err(|_| malformed()),
            _ => Err(malformed()),
        }
    }
}

/// 一项登记好的固定配置项。`set` 负责校验保存的值并写入 `RuntimeConfig` 字段:它必须
/// 拒绝会让网关无法运行的值,因为保存的值每次启动都会重新应用。
pub(super) struct Definition {
    key: &'static str,
    title: &'static str,
    desc: &'static str,
    group: &'static str,
    kind: Kind,
    required: bool,
    /// 把这一项恢复成内置的默认值(控制台没有保存过这一项时生效的值)。
    reset: fn(&mut RuntimeConfig),
    /// 当前生效的值。
    value: fn(&RuntimeConfig) -> Value,
    set: fn(&mut RuntimeConfig, &Value) -> Result<(), GatewayError>,
}

impl Definition {
    /// 值存进库里的文本;值的形状与这一项的类型不符时出错。
    fn encode(&self, value: &Value) -> Result<String, GatewayError> {
        self.kind.encode(value)
    }

    fn item(&self, defaults: &RuntimeConfig, current: &RuntimeConfig) -> Item {
        Item {
            item_title: self.title.to_owned(),
            item_key: self.key.to_owned(),
            item_desc: self.desc,
            item_type: self.kind.name(),
            item_default: (self.value)(defaults),
            item_value: (self.value)(current),
            item_required: self.required,
            // 登记好的固定配置项不能在页面上删除。
            item_delete: false,
        }
    }
}

/// 可管理的固定配置项,按页面上的顺序排列。
const ITEMS: &[Definition] = &[
    Definition {
        key: "upstream_timeout_secs",
        title: "上游超时（秒）",
        desc: "连接、响应头、首个 payload、流空闲和 OAuth 共用的上游超时。",
        group: "global_setting",
        kind: Kind::Input,
        required: false,
        reset: |config| config.upstream_timeout_secs = DEFAULT_UPSTREAM_TIMEOUT_SECS,
        value: |config| Value::Text(config.upstream_timeout_secs.to_string()),
        set: |config, value| {
            config.upstream_timeout_secs = text(value)?
                .parse::<u64>()
                .ok()
                .filter(|secs| *secs > 0)
                .ok_or_else(|| bad("上游超时须为大于零的整数秒。"))?;
            Ok(())
        },
    },
    Definition {
        key: "raycast_signature_secret",
        title: "Raycast 签名密钥",
        desc: "计算 X-Raycast-Signature-v2 请求头所用的密钥；保存后立即生效。",
        group: "global_setting",
        kind: Kind::Input,
        required: true,
        // 还没有在控制台设置过:这时不向上游发送任何请求。
        reset: |config| config.raycast_signature_secret.clear(),
        value: |config| Value::Text(config.raycast_signature_secret.clone()),
        set: |config, value| {
            config.raycast_signature_secret = text(value)?.to_owned();
            Ok(())
        },
    },
    Definition {
        key: "api_key",
        title: "全局 API Key",
        desc: "直接访问网关管理接口和推理接口所用的密钥；托管 API Key 不受影响。",
        group: "global_setting",
        kind: Kind::Input,
        required: true,
        // 还没有在控制台设置过:这时没有 Key 能通过全局鉴权。
        reset: |config| config.api_key.clear(),
        value: |config| Value::Text(config.api_key.clone()),
        // 全局 API Key 会出现在请求头里:可见 ASCII,不含空白。
        set: |config, value| {
            let value = text(value)?;
            if !value.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(bad("全局 API Key 只能使用不含空白的可见 ASCII 字符。"));
            }
            config.api_key = value.to_owned();
            Ok(())
        },
    },
];

/// The definition of the fixed item named `key`, if there is one.
pub(super) fn definition(key: &str) -> Option<&'static Definition> {
    ITEMS.iter().find(|item| item.key == key)
}

/// Whether `key` names a managed item.
#[cfg(test)]
pub(super) fn is_known(key: &str) -> bool {
    definition(key).is_some() || is_dynamic(key)
}

/// The dynamic group that owns `key`, with the item's number. An item of a
/// dynamic group is keyed `<key_prefix><number>`; `rule_03` and `rule_3` are
/// the same item, so only the canonical spelling is accepted.
fn dynamic_item(key: &str) -> Option<(&'static DynamicGroup, u32)> {
    GROUPS
        .iter()
        .filter_map(|group| group.dynamic.as_ref())
        .find_map(|dynamic| {
            let digits = key.strip_prefix(dynamic.key_prefix)?;
            let number = digits.parse::<u32>().ok().filter(|number| *number > 0)?;
            (format!("{}{number}", dynamic.key_prefix) == key).then_some((dynamic, number))
        })
}

/// Whether `key` names an item of a dynamic group ("规则替换"). These items are
/// created and deleted from the console, so there is no fixed list of them.
pub(super) fn is_dynamic(key: &str) -> bool {
    dynamic_item(key).is_some()
}

/// The saved items of the dynamic groups as `(key, number)`, in the order they
/// apply: by number.
fn ordered_dynamic_items(saved: &BTreeMap<String, String>) -> Vec<(&str, u32)> {
    let mut items: Vec<_> = saved
        .keys()
        .filter_map(|key| Some((key.as_str(), dynamic_item(key)?.1)))
        .collect();
    items.sort_by_key(|(_, number)| *number);
    items
}

/// 页面描述:渲染哪些分组和配置项、每一项的默认值,以及当前的值。`saved` 是
/// 库里保存的值:规则替换的规则只存在于其中,按序号从小到大列出。
pub(crate) fn groups(current: &RuntimeConfig, saved: &BTreeMap<String, String>) -> Vec<Group> {
    let defaults = with_defaults(current);
    GROUPS
        .iter()
        .map(|group| {
            let items = match &group.dynamic {
                Some(dynamic) => ordered_dynamic_items(saved)
                    .into_iter()
                    .map(|(key, number)| {
                        let mut item = template(dynamic);
                        item.item_title = format!("{} {number}", dynamic.item_title);
                        item.item_key = key.to_owned();
                        item.item_value = rule_value(&saved[key]);
                        item
                    })
                    .collect(),
                None => ITEMS
                    .iter()
                    .filter(|item| item.group == group.key)
                    .map(|item| item.item(&defaults, current))
                    .collect(),
            };
            Group {
                group_title: group.title,
                group_key: group.key,
                group_items: items,
                group_item_template: group.dynamic.as_ref().map(template),
            }
        })
        .collect()
}

/// 动态分组里一行的模板:也是新增一行的起点。模板的 `item_key` 是新配置项 key 的
/// 前缀,页面在后面接上序号。
fn template(dynamic: &DynamicGroup) -> Item {
    Item {
        item_title: dynamic.item_title.to_owned(),
        item_key: dynamic.key_prefix.to_owned(),
        item_desc: dynamic.item_desc,
        item_type: Kind::Pair.name(),
        item_default: Value::Pair(String::new(), String::new()),
        item_value: Value::Pair(String::new(), String::new()),
        item_required: false,
        item_delete: true,
    }
}

/// An empty value means "clear this item", which returns it to its default.
/// A required item has no default to return to, so clearing it is refused.
pub(super) fn check_clear(key: &str) -> Result<(), GatewayError> {
    match definition(key).filter(|item| item.required) {
        Some(item) => Err(bad(format!("「{}」不能为空。", item.title))),
        None => Ok(()),
    }
}

/// Whether `key` can be deleted from the console.
pub(super) fn is_deletable(key: &str) -> bool {
    is_dynamic(key)
}

/// The error for a `delete` request on an item that cannot be deleted.
pub(super) fn cannot_delete(key: &str) -> GatewayError {
    match definition(key) {
        Some(item) => bad(format!("「{}」不能删除。", item.title)),
        None => bad(format!("未知的配置项：{key}")),
    }
}

/// The error for an `add` request whose key does not name an item the console
/// can add.
pub(super) fn not_addable(key: &str) -> GatewayError {
    bad(format!("不能新增配置项：{key}"))
}

/// 值存进库里的文本。`key` 必须是可管理的配置项(固定配置项或规则);值的形状与
/// 它的类型不符时出错,错误信息里带上配置项。
pub(super) fn encode(key: &str, value: &Value) -> Result<String, GatewayError> {
    match definition(key) {
        Some(item) => item.encode(value),
        None if is_dynamic(key) => Kind::Pair.encode(value),
        None => return Err(bad(format!("未知的配置项：{key}"))),
    }
    .map_err(|_| bad(format!("配置项 {key} 的值与它的类型不符。")))
}

/// `template` 的其余字段不变,可管理的各项回到内置默认值(没有任何规则)。
fn with_defaults(template: &RuntimeConfig) -> RuntimeConfig {
    let mut config = template.clone();
    for item in ITEMS {
        (item.reset)(&mut config);
    }
    config.body_rules.clear();
    config
}

/// 以 `template` 为底板,可管理的各项先回到内置默认值,再写入控制台保存的值,
/// 并校验每一个值。其余字段原样取自 `template`。
///
/// 没有对应配置项的键会被忽略:某一项下线后留在库里的旧值不会挡住启动。
///
/// 可管理的各项因此只由 `saved` 和内置默认值决定:`template` 里这几项原有的值
/// (例如测试用结构体字面量直接填入的 API Key)不会保留,除非它也在 `saved` 里。
pub(crate) fn apply(
    template: &RuntimeConfig,
    saved: &BTreeMap<String, String>,
) -> Result<RuntimeConfig, GatewayError> {
    let (config, mut rejected) = with_saved_values(template, saved);
    match rejected.pop() {
        Some((_, error)) => Err(error),
        None => Ok(config),
    }
}

/// 启动时应用保存的值。保存的值不再合法时(库被手工改动,或校验规则后来变严),
/// 这一项被跳过并回到内置默认值,其余照常生效:服务照常启动,登录控制台即可改正。
pub(crate) fn apply_saved(
    template: &RuntimeConfig,
    saved: &BTreeMap<String, String>,
) -> RuntimeConfig {
    let (config, rejected) = with_saved_values(template, saved);
    for (key, error) in rejected {
        crate::trace_error!("settings", "ignoring saved setting {}: {}", key, error);
    }
    config
}

/// 写入保存的值,并返回没有通过校验的 `(配置项 key, 原因)`。
fn with_saved_values(
    template: &RuntimeConfig,
    saved: &BTreeMap<String, String>,
) -> (RuntimeConfig, Vec<(String, GatewayError)>) {
    let mut config = with_defaults(template);
    let mut rejected = Vec::new();
    for item in ITEMS {
        let Some(stored) = saved.get(item.key) else {
            continue;
        };
        let result = item.kind.decode(stored).and_then(|value| {
            if value.is_empty() {
                if item.required {
                    Err(bad(format!("「{}」不能为空。", item.title)))
                } else {
                    Ok(())
                }
            } else {
                (item.set)(&mut config, &value)
            }
        });
        if let Err(error) = result {
            rejected.push((item.key.to_owned(), error));
        }
    }
    // 规则按序号从小到大依次生效。
    for (key, number) in ordered_dynamic_items(saved) {
        let Some(stored) = saved.get(key) else {
            continue;
        };
        let result = Kind::Pair
            .decode(stored)
            .and_then(|value| set_rule(&mut config, number, &value));
        if let Err(error) = result {
            rejected.push((key.to_owned(), error));
        }
    }
    (config, rejected)
}

/// 追加第 `number` 条规则。只填了替换内容而没有请求体内容的规则无从匹配,
/// 拒绝保存;两个输入框都为空的规则不生效。
fn set_rule(config: &mut RuntimeConfig, number: u32, value: &Value) -> Result<(), GatewayError> {
    let Value::Pair(match_, replacement) = value else {
        return Err(malformed());
    };
    // 两个输入框都为空的规则等同于不存在(库里的值是手工改动才会出现)。
    if match_.is_empty() && replacement.is_empty() {
        return Ok(());
    }
    if match_.is_empty() {
        return Err(bad(format!("「规则 {number}」需要先填写请求体内容。")));
    }
    config
        .body_rules
        .push([match_.clone(), replacement.clone()]);
    Ok(())
}

/// 拒绝与某个托管 API Key 相同的新全局 API Key:否则该托管 Key 自己的
/// 限额会悄悄失效。
pub(crate) fn check_api_key(
    next: &RuntimeConfig,
    current: &RuntimeConfig,
    is_managed: impl Fn(&str) -> bool,
) -> Result<(), GatewayError> {
    if next.api_key != current.api_key && is_managed(&next.api_key) {
        return Err(bad("全局 API Key 与已托管的 API Key 重复。"));
    }
    Ok(())
}

/// INPUT 类型的值;形状不对时报错。
fn text(value: &Value) -> Result<&str, GatewayError> {
    match value {
        Value::Text(text) => Ok(text),
        Value::Pair(..) => Err(malformed()),
    }
}

/// 库里一条规则的值还原成页面上的值;文本损坏时按没有填写处理。
fn rule_value(stored: &str) -> Value {
    Kind::Pair
        .decode(stored)
        .unwrap_or(Value::Pair(String::new(), String::new()))
}

/// 值的形状与配置项的类型不符,或者库里保存的文本无法还原成值。
fn malformed() -> GatewayError {
    GatewayError::BadRequest("配置项的值与它的类型不符。".into())
}

fn bad(message: impl Into<String>) -> GatewayError {
    GatewayError::BadRequest(message.into())
}

#[cfg(test)]
#[path = "../../tests/unit/settings/items.rs"]
mod items_tests;
