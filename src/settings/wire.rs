//! 系统设置页的接口数据:与控制台约定的分组 / 配置项结构,以及保存入参。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 页面上的一张卡片。
#[derive(Serialize)]
pub(crate) struct Group {
    pub group_title: &'static str,
    pub group_key: &'static str,
    pub group_items: Vec<Item>,
    /// 有值表示这一组可以在页面上追加配置项(卡片右上角有"添加"按钮),值是新
    /// 增一行的模板:它的 `item_key` 是新配置项 key 的前缀,页面在后面接上序号。
    pub group_item_template: Option<Item>,
}

/// 卡片中的一项配置。页面按 `item_type` 选择输入控件,目前有 `INPUT` 和
/// `INPUT_GROUP` 两种,值的形状见 [`Value`]。
#[derive(Serialize)]
pub(crate) struct Item {
    pub item_title: String,
    pub item_key: String,
    pub item_desc: &'static str,
    pub item_type: &'static str,
    /// 控制台没有保存过这一项时生效的值(内置默认值)。
    pub item_default: Value,
    /// 当前生效的值。
    pub item_value: Value,
    pub item_required: bool,
    /// 页面上是否提供删除这一项的按钮。
    pub item_delete: bool,
}

/// 一项配置的值:`INPUT` 是一段文本,`INPUT_GROUP` 是一对文本
/// [请求体内容, 替换内容]。接口上前者是 JSON 字符串,后者是两个字符串的数组;
/// 形状不符时接口返回的错误说明它应当是什么样子。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum Value {
    Text(String),
    Pair(String, String),
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Value;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string, or an array of the two strings [match, replacement]")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Value, E> {
                Ok(Value::Text(text.to_owned()))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Value, A::Error> {
                let mut text =
                    || -> Result<Option<String>, A::Error> { seq.next_element::<String>() };
                let (Some(match_), Some(replacement)) = (text()?, text()?) else {
                    return Err(serde::de::Error::custom(
                        "an INPUT_GROUP value needs both [match, replacement]; use an empty string for either",
                    ));
                };
                if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::custom(
                        "an INPUT_GROUP value has exactly two strings [match, replacement]",
                    ));
                }
                Ok(Value::Pair(match_, replacement))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl Value {
    /// 没有填写任何内容。
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Text(text) => text.is_empty(),
            Self::Pair(match_, replacement) => match_.is_empty() && replacement.is_empty(),
        }
    }
}

/// 保存入参:只带这一组的改动。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    /// 改动过的配置项。没有填写任何内容的值(空字符串,或两个都为空的数组)表示
    /// 清除这一项。可以省略:只删除配置项的保存请求没有这一项。
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// 要删除的配置项,只允许删除页面上带删除按钮的项。
    #[serde(default)]
    pub delete: Vec<String>,
    /// `values` 里本次新增的配置项;其中任何一项已经存在时整次保存都不生效。
    #[serde(default)]
    pub add: Vec<String>,
}

impl Update {
    /// 没有任何改动。
    pub(crate) fn is_empty(&self) -> bool {
        self.values.is_empty() && self.delete.is_empty() && self.add.is_empty()
    }
}
