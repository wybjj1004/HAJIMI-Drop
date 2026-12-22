use hajimi_core::LocalizedMessage;
use serde_json::{json, Value};
use std::{fs, path::Path};

pub struct Catalog(Vec<Value>);
impl Catalog {
    #[cfg(windows)]
    pub fn preview(
        &self,
        profile: &hajimi_core::Profile,
        plan: &hajimi_core::planner::ExecutionPlan,
        title: &str,
    ) {
        use hajimi_core::{planner::StepStatus, ActionSpec};
        let messages =
            |items: &[LocalizedMessage]| items.iter().map(|m| self.message(m)).collect::<Vec<_>>();
        let title = self.label(title);
        for (index, c) in plan.chains.iter().enumerate() {
            let matches = c
                .matches
                .iter()
                .map(|hit| {
                    let rule = &profile.rules[hit.rule_index];
                    json!({"rule_id":rule.id,"name":rule.name,"reason":self.message(&hit.reason)})
                })
                .collect::<Vec<_>>();
            let steps = c
                .steps
                .iter()
                .map(|s| {
                    let key = match s.action {
                        ActionSpec::Move { .. } => "action.move",
                        ActionSpec::Rename { .. } => "action.rename",
                        ActionSpec::Copy { .. } => "action.copy",
                        ActionSpec::Delete {
                            permanent: true, ..
                        } => "action.delete_permanent",
                        ActionSpec::Delete { .. } => "action.delete_trash",
                        ActionSpec::Ignore { .. } => "action.ignore",
                        ActionSpec::Compress { .. } => "action.compress",
                        ActionSpec::Extract { .. } => "action.extract",
                        ActionSpec::Encrypt { .. } => "action.encrypt",
                        ActionSpec::Decrypt { .. } => "action.decrypt",
                        ActionSpec::Split { .. } => "action.split",
                        ActionSpec::Join { .. } => "action.join",
                        ActionSpec::CreateShortcut { .. } => "action.create_shortcut",
                        ActionSpec::CopyToClipboard { .. } => "action.copy_to_clipboard",
                        ActionSpec::ChangeProperties { .. } => "action.change_properties",
                        ActionSpec::Print { .. } => "action.print",
                        ActionSpec::OpenWith { .. } => "action.open_with",
                        ActionSpec::CreateList { .. } => "action.create_list",
                        ActionSpec::CreatePlaylist { .. } => "action.create_playlist",
                        ActionSpec::CreateGallery { .. } => "action.create_gallery",
                        // 修改点(S6-03): 补齐 CLI 预览标签映射（加密上传与加密邮件）
                        ActionSpec::Upload { .. } => "action.upload",
                        ActionSpec::SendMail { .. } => "action.send_mail",
                        ActionSpec::Unknown(_) => "action.unsupported",
                    };
                    let (status, reason) = match &s.status {
                        StepStatus::Planned => ("cli.planned", None),
                        StepStatus::Skipped => ("status.skipped", None),
                        StepStatus::Rejected(m) => ("cli.rejected", Some(self.message(m))),
                        StepStatus::NotReached(m) => ("cli.not_reached", Some(self.message(m))),
                    };
                    let conflict = s
                        .conflict
                        .as_ref()
                        .map(|v| json!({"policy":v.policy,"within_plan":v.within_plan}));
                    json!({
                        "rule_id":profile.rules[s.rule_index].id, "action_index":s.action_index,
                        "action":s.action, "label":self.label(key), "from":s.from, "to":s.to,
                        "output":s.output, "status":self.label(status), "reason":reason,
                        "conflict":conflict, "warnings":messages(&s.warnings)
                    })
                })
                .collect::<Vec<_>>();
            println!(
                "{}",
                json!({
                    "message":title, "profile_id":profile.id, "chain":index, "source":c.source,
                    "matches":matches, "steps":steps, "risks":messages(&c.risks),
                    "notice":c.steps.is_empty().then(||self.label("cli.no_match")),
                    "default_selected":c.default_selected, "requires_revalidation":plan.requires_revalidation
                })
            );
        }
    }
    pub fn load(lang: &str, config: Option<&Path>) -> Self {
        let mut catalogs = Vec::new();
        if let Some(dir) = config.and_then(Path::parent) {
            for file in fs::read_dir(dir.join("locales"))
                .into_iter()
                .flatten()
                .flatten()
            {
                if file.path().extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let Ok(bytes) = fs::read(file.path()) else {
                    continue;
                };
                let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                if value["_meta"]["code"] == lang {
                    catalogs.push(value);
                    break;
                }
            }
        }
        let en = include_str!("../../../locales/en-US.json");
        let zh = include_str!("../../../locales/zh-CN.json");
        for source in if lang == "zh-CN" { [zh, en] } else { [en, zh] } {
            if let Ok(v) = serde_json::from_str(source) {
                catalogs.push(v);
            }
        }
        Self(catalogs)
    }
    pub fn lookup<'a>(&'a self, key: &'a str) -> &'a str {
        self.0
            .iter()
            .find_map(|v| {
                key.split('.')
                    .try_fold(v, |node, k| node.get(k))?
                    .as_str()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(key)
    }
    pub fn label(&self, key: &str) -> Value {
        self.message(&LocalizedMessage::new(key))
    }
    pub fn message(&self, m: &LocalizedMessage) -> Value {
        let mut text = String::new();
        let mut rest = self.lookup(&m.key);
        while let Some((prefix, token)) = rest.split_once('{') {
            let Some((name, suffix)) = token.split_once('}') else {
                break;
            };
            text.push_str(prefix);
            if let Some(value) = m.params.get(name) {
                if let Some(s) = value.as_str() {
                    text.push_str(s);
                } else {
                    text.push_str(&value.to_string());
                }
            } else {
                text.push_str(&format!("{{{name}}}"));
            }
            rest = suffix;
        }
        text.push_str(rest);
        json!({"key":m.key,"params":m.params,"text":text})
    }
}
