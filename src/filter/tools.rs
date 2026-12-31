use super::{FilterRun, Scope, growth_error};
use crate::{core::ToolCall, error::GatewayError};
use serde_json::Value;
use std::collections::HashMap;

/// 每次发送单独建立映射，只对本次声明的本地工具生效。
#[derive(Clone, Default)]
pub(crate) struct ToolAliases {
    forward: HashMap<String, String>,
    reverse: HashMap<String, String>,
}

impl ToolAliases {
    pub(crate) fn is_empty(&self) -> bool {
        self.reverse.is_empty()
    }

    pub(crate) fn restore(
        &self,
        call: &mut ToolCall,
        growth_left: &mut usize,
    ) -> Result<(), GatewayError> {
        if let Some(original) = self.reverse.get(&call.name) {
            charge_growth(growth_left, &call.name, original)?;
            call.name.clone_from(original);
        }
        if let Ok(mut json) = serde_json::from_str::<Value>(&call.arguments)
            && rewrite_selection(&mut json, &self.reverse, growth_left)?
        {
            call.arguments = json.to_string();
        }
        Ok(())
    }
}

fn charge_growth(left: &mut usize, from: &str, to: &str) -> Result<(), GatewayError> {
    *left = left
        .checked_sub(to.len().saturating_sub(from.len()))
        .ok_or_else(growth_error)?;
    Ok(())
}

// 只把工具搜索的显式 select: 引用当作工具名，不改写任意用户文本。
fn rewrite_selection(
    value: &mut Value,
    aliases: &HashMap<String, String>,
    growth_left: &mut usize,
) -> Result<bool, GatewayError> {
    let Some(Value::String(query)) = value.get_mut("query") else {
        return Ok(false);
    };
    let Some(names) = query.strip_prefix("select:") else {
        return Ok(false);
    };
    let mut changed = false;
    let mut output = String::from("select:");
    for (index, part) in names.split(',').enumerate() {
        if index != 0 {
            output.push(',');
        }
        let trimmed = part.trim();
        if let Some(name) = aliases.get(trimmed) {
            charge_growth(growth_left, trimmed, name)?;
            let start = part.len() - part.trim_start().len();
            output.push_str(&part[..start]);
            output.push_str(name);
            output.push_str(&part[start + trimmed.len()..]);
            changed = true;
        } else {
            output.push_str(part);
        }
    }
    if changed {
        *query = output;
    }
    Ok(changed)
}

impl FilterRun<'_> {
    fn description(&mut self, text: &mut String) -> Result<(), GatewayError> {
        // 自定义工具将输入语法拼在说明末尾，语法必须原样保留。
        if !self.includes(Scope::ToolDescription) || text.starts_with("Input grammar:\n") {
            return Ok(());
        }
        let grammar = text.find("\n\nInput grammar:\n").map(|i| text.split_off(i));
        self.text(Scope::ToolDescription, text)?;
        if let Some(grammar) = grammar {
            text.push_str(&grammar);
        }
        Ok(())
    }

    /// 只遍历 Schema 子节点，跳过 enum、const、default、examples 等数据。
    fn schema(&mut self, schema: &mut Value) -> Result<bool, GatewayError> {
        let mut changed = false;
        if let Some(fields) = schema.as_object_mut() {
            for (key, value) in fields {
                match key.as_str() {
                    "description" => {
                        if let Value::String(s) = value {
                            changed |= self.text(Scope::ToolParameters, s)?;
                        }
                    }
                    "properties" | "patternProperties" | "$defs" | "definitions"
                    | "dependentSchemas" | "dependencies" => {
                        if let Some(map) = value.as_object_mut() {
                            for child in map.values_mut() {
                                changed |= self.schema(child)?;
                            }
                        }
                    }
                    "items" | "prefixItems" | "oneOf" | "anyOf" | "allOf" => {
                        if let Some(items) = value.as_array_mut() {
                            for item in items {
                                changed |= self.schema(item)?;
                            }
                        } else {
                            changed |= self.schema(value)?;
                        }
                    }
                    "additionalProperties"
                    | "additionalItems"
                    | "contains"
                    | "propertyNames"
                    | "unevaluatedItems"
                    | "unevaluatedProperties"
                    | "not"
                    | "if"
                    | "then"
                    | "else"
                    | "contentSchema" => changed |= self.schema(value)?,
                    _ => {}
                }
            }
        }
        Ok(changed)
    }

    fn argument_values(&mut self, value: &mut Value) -> Result<bool, GatewayError> {
        let mut changed = false;
        match value {
            Value::String(s) => return self.text(Scope::ToolArguments, s),
            Value::Array(items) => {
                for item in items {
                    changed |= self.argument_values(item)?;
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    changed |= self.argument_values(item)?;
                }
            }
            _ => {}
        }
        Ok(changed)
    }

    pub(crate) fn arguments(
        &mut self,
        text: &mut String,
        aliases: &ToolAliases,
    ) -> Result<(), GatewayError> {
        let filter = self.includes(Scope::ToolArguments);
        if !filter && aliases.is_empty() {
            return Ok(());
        }
        let mut json = match serde_json::from_str::<Value>(text) {
            Ok(json) => json,
            Err(_) if !filter => return Ok(()),
            Err(_) => {
                return Err(GatewayError::BadRequest(
                    "历史工具调用参数必须是有效的 JSON".into(),
                ));
            }
        };
        let before = self.growth_left;
        let mut changed = !aliases.is_empty()
            && rewrite_selection(&mut json, &aliases.forward, &mut self.growth_left)?;
        if filter {
            // 映射后的显式工具引用必须与声明一致，不再对其做参数文本替换。
            if changed && let Value::Object(fields) = &mut json {
                for (key, value) in fields {
                    if key != "query" {
                        self.argument_values(value)?;
                    }
                }
            } else {
                changed |= self.argument_values(&mut json)?;
            }
        }
        if changed {
            let output = json.to_string();
            // JSON 转义本身也可能扩展文本。
            self.growth_left = self.growth_left.min(
                before
                    .checked_sub(output.len().saturating_sub(text.len()))
                    .ok_or_else(growth_error)?,
            );
            *text = output;
        }
        Ok(())
    }

    fn name(&mut self, name: &mut String) -> Result<(), GatewayError> {
        if self.text(Scope::ToolName, name)?
            && (name.is_empty()
                || name
                    .chars()
                    .any(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.' | ':'))
                || matches!(name.as_str(), "none" | "required" | "auto"))
        {
            return Err(GatewayError::BadRequest(
                "过滤后的工具名为空、包含非法字符或与工具策略冲突".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn tools(&mut self, tools: &mut [Value]) -> Result<ToolAliases, GatewayError> {
        let mut aliases = ToolAliases::default();
        let rename = self.includes(Scope::ToolName);
        let parameters = self.includes(Scope::ToolParameters);
        if !rename && !parameters && !self.includes(Scope::ToolDescription) {
            return Ok(aliases);
        }
        let mut names = HashMap::new();
        if rename {
            for tool in tools.iter() {
                if let Some(name) = tool["function"]["name"]
                    .as_str()
                    .or_else(|| tool["name"].as_str())
                {
                    *names.entry(name.to_ascii_lowercase()).or_insert(0) += 1;
                }
            }
        }
        for tool in tools {
            if tool["type"] != "local_tool" {
                continue;
            }
            let function = &mut tool["function"];
            if let Some(Value::String(s)) = function.get_mut("description") {
                self.description(s)?;
            }
            if parameters && let Some(schema) = function.get_mut("parameters") {
                self.schema(schema)?;
            }
            if rename && let Some(Value::String(name)) = function.get_mut("name") {
                let original = name.clone();
                self.name(name)?;
                if *name == original {
                    continue;
                }
                if names[&original.to_ascii_lowercase()] > 1
                    || (!name.eq_ignore_ascii_case(&original)
                        && names.insert(name.to_ascii_lowercase(), 1).is_some())
                {
                    return Err(GatewayError::BadRequest(format!(
                        "过滤后的工具名冲突：{name}"
                    )));
                }
                aliases.forward.insert(original.clone(), name.clone());
                aliases.reverse.insert(name.clone(), original);
            }
        }
        Ok(aliases)
    }

    pub(crate) fn reference(
        &mut self,
        name: &mut String,
        aliases: &ToolAliases,
    ) -> Result<(), GatewayError> {
        if let Some(mapped) = aliases.forward.get(name) {
            charge_growth(&mut self.growth_left, name, mapped)?;
            name.clone_from(mapped);
        }
        Ok(())
    }

    pub(crate) fn preview(&mut self, scope: Scope, text: &mut String) -> Result<(), GatewayError> {
        match scope {
            Scope::ToolParameters => {
                let mut schema: Value = serde_json::from_str(text).map_err(|_| {
                    GatewayError::BadRequest("请输入有效的工具参数 Schema JSON".into())
                })?;
                if self.schema(&mut schema)? {
                    *text = serde_json::to_string_pretty(&schema)?;
                }
            }
            Scope::ToolArguments => self.arguments(text, &ToolAliases::default())?,
            Scope::ToolName => self.name(text)?,
            Scope::ToolDescription => self.description(text)?,
            _ => {
                self.text(scope, text)?;
            }
        }
        Ok(())
    }
}
