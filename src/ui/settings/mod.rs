mod input;
use super::data::Profiles;
use crate::providers::models;
mod usage;
mod view;

use super::{K, s};
use crate::{
    cli::{Config, Overrides, Role},
    config,
    domain::Agent,
    store::Db,
};
use anyhow::{Context, Result};

use serde_json::{Value, json};
use std::{collections::HashMap, sync::mpsc};

#[derive(Clone, Copy, PartialEq)]
enum ConfigField {
    Runner,
    Model,
    Effort,
}
const CONFIG_ROWS: [(Role, ConfigField, &str); 6] = [
    (Role::Review, ConfigField::Runner, "Review · Runner"),
    (Role::Review, ConfigField::Model, "Review · Model"),
    (Role::Review, ConfigField::Effort, "Review · Effort"),
    (Role::Fix, ConfigField::Runner, "Fix · Runner"),
    (Role::Fix, ConfigField::Model, "Fix · Model"),
    (Role::Fix, ConfigField::Effort, "Fix · Effort"),
];
struct ConfigChoice {
    value: Option<String>,
    label: String,
    current: bool,
}
struct ModelEdit {
    role: Role,
    text: String,
    cursor: usize,
}

#[derive(Default, PartialEq)]
enum Panel {
    #[default]
    Config,
    ConfigPick,
}

#[derive(Default)]
pub(super) struct Settings {
    config: Value,
    config_row: usize,
    config_choices: Vec<ConfigChoice>,
    model_edit: Option<ModelEdit>,
    models: HashMap<String, Vec<models::ModelOption>>,
    models_rx: Option<mpsc::Receiver<(String, Vec<models::ModelOption>)>>,
    models_loading: bool,
    pos: usize,
    panel: Panel,
    usage: usage::Usage,
}

impl Settings {
    pub(super) fn editing(&self) -> bool {
        self.model_edit.is_some()
    }

    pub(super) fn is_loading(&self) -> bool {
        self.models_loading || self.usage.loading()
    }

    fn move_by(&mut self, delta: isize) {
        let count = match self.panel {
            Panel::Config => CONFIG_ROWS.len(),
            Panel::ConfigPick => self.config_choices.len(),
        };
        self.pos = self
            .pos
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }

    pub(super) fn open(&mut self) -> Result<()> {
        self.config = load_config(&Db::open()?)?;
        self.models
            .entry("claude".into())
            .or_insert_with(models::claude_models);
        if (!self.models.contains_key("codex") || !self.models.contains_key("agy"))
            && self.models_rx.is_none()
        {
            let (tx, rx) = mpsc::channel();
            self.models_rx = Some(rx);
            self.models_loading = true;
            std::thread::spawn(move || {
                for runner in ["codex", "agy"] {
                    let list = models::list_models(runner);
                    if tx.send((runner.to_owned(), list)).is_err() {
                        break;
                    }
                }
            });
        }
        self.panel = Panel::Config;
        self.pos = self.config_row;
        Ok(())
    }
    fn build_config_choices(&mut self) {
        let (role, field, _) = CONFIG_ROWS[self.config_row];
        let profile = &self.config[role.key()];
        let runner = s(&profile["runner"]);
        let model = s(&profile["model"]);
        let effort = s(&profile["effort"]);
        self.config_choices = match field {
            ConfigField::Runner => models::RUNNERS
                .into_iter()
                .map(|id| ConfigChoice {
                    value: Some(id.into()),
                    label: match id {
                        "claude" => "Claude".into(),
                        "codex" => "Codex".into(),
                        "agy" => "AGY".into(),
                        _ => id.into(),
                    },
                    current: runner == id,
                })
                .collect(),
            ConfigField::Model => {
                let mut out = vec![ConfigChoice {
                    value: Some(String::new()),
                    label: "Default".into(),
                    current: model.is_empty(),
                }];
                if let Some(list) = self.models.get(runner) {
                    for m in list {
                        let label = if m.label == m.id {
                            m.label.clone()
                        } else {
                            format!("{} ({})", m.label, m.id)
                        };
                        out.push(ConfigChoice {
                            value: Some(m.id.clone()),
                            label,
                            current: model == m.id,
                        });
                    }
                }
                if !model.is_empty() && !out.iter().any(|c| c.value.as_deref() == Some(model)) {
                    out.insert(
                        1,
                        ConfigChoice {
                            value: Some(model.into()),
                            label: model.into(),
                            current: true,
                        },
                    );
                }
                out.push(ConfigChoice {
                    value: None,
                    label: "Custom model…".into(),
                    current: false,
                });
                out
            }
            ConfigField::Effort => {
                let selected_model = self
                    .models
                    .get(runner)
                    .and_then(|list| list.iter().find(|m| m.id == model));
                let mut out = vec![ConfigChoice {
                    value: Some(String::new()),
                    label: "Default".into(),
                    current: effort.is_empty(),
                }];
                for level in models::effort_choices(runner, selected_model) {
                    out.push(ConfigChoice {
                        current: effort == level,
                        label: level.clone(),
                        value: Some(level),
                    });
                }
                out
            }
        };
    }
    fn save_config(
        &mut self,
        role: Role,
        profile: Overrides,
        resolved_profiles: &mut Profiles,
        message: &mut String,
    ) -> Result<()> {
        let (saved, resolved) = set_config(&Db::open()?, role, profile)?;
        if !self.config.is_object() {
            self.config = json!({});
        }
        self.config[role.key()] = saved;
        resolved_profiles.set_profile(role, resolved);
        *message = "Saved".into();
        Ok(())
    }
    fn edit_model(
        &mut self,
        key: K,
        paste: Option<String>,
        resolved: &mut Profiles,
        message: &mut String,
    ) -> Result<()> {
        let model = self.model_edit.as_mut().unwrap();
        match key {
            K::Esc => {
                self.model_edit = None;
                message.clear();
            }
            K::Enter => {
                let role = model.role;
                let trimmed = model.text.trim();
                let value = if trimmed.is_empty() {
                    "default"
                } else {
                    trimmed
                }
                .to_owned();
                self.model_edit = None;
                self.save_config(
                    role,
                    Overrides {
                        model: Some(value),
                        ..Overrides::default()
                    },
                    resolved,
                    message,
                )?;
            }
            _ => {
                let paste = paste.map(|text| text.chars().filter(|c| !c.is_control()).collect());
                super::components::edit_text(&mut model.text, &mut model.cursor, key, paste);
            }
        }
        Ok(())
    }

    fn enter(&mut self, resolved: &mut Profiles, message: &mut String) -> Result<()> {
        let i = self.pos;
        match self.panel {
            Panel::Config => {
                self.config_row = i;
                self.build_config_choices();
                self.pos = self
                    .config_choices
                    .iter()
                    .position(|c| c.current)
                    .unwrap_or(0);
                self.panel = Panel::ConfigPick;
            }
            Panel::ConfigPick => {
                let (role, field, _) = CONFIG_ROWS[self.config_row];
                let choice = self
                    .config_choices
                    .get(i)
                    .context("No config option selected")?;
                match &choice.value {
                    None => {
                        let text = s(&self.config[role.key()]["model"]).to_owned();
                        self.model_edit = Some(ModelEdit {
                            role,
                            cursor: text.len(),
                            text,
                        });
                        self.panel = Panel::Config;
                        self.pos = self.config_row;
                    }
                    Some(val) => {
                        let v = if val.is_empty() {
                            "default".to_owned()
                        } else {
                            val.clone()
                        };
                        let profile = match field {
                            ConfigField::Runner => Overrides {
                                runner: Some(v),
                                ..Overrides::default()
                            },
                            ConfigField::Model => Overrides {
                                model: Some(v),
                                ..Overrides::default()
                            },
                            ConfigField::Effort => Overrides {
                                effort: Some(v),
                                ..Overrides::default()
                            },
                        };
                        self.save_config(role, profile, resolved, message)?;
                        self.panel = Panel::Config;
                        self.pos = self.config_row;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn poll(&mut self, visible: bool) -> bool {
        let mut dirty = self.usage.poll(visible && self.panel == Panel::Config);
        if let Some(rx) = &self.models_rx {
            let mut updates = Vec::new();
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok(item) => updates.push(item),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if !updates.is_empty() {
                for (runner, list) in updates {
                    self.models.insert(runner, list);
                }
                if self.panel == Panel::ConfigPick {
                    let selected = self
                        .config_choices
                        .get(self.pos)
                        .and_then(|c| c.value.clone());
                    self.build_config_choices();
                    if let Some(sel) = selected
                        && let Some(idx) = self
                            .config_choices
                            .iter()
                            .position(|c| c.value.as_deref() == Some(sel.as_str()))
                    {
                        self.pos = idx;
                    }
                    self.pos = self.pos.min(self.config_choices.len().saturating_sub(1));
                }
                dirty = true;
            }
            if disconnected {
                self.models_rx = None;
                self.models_loading = false;
                dirty = true;
            }
        }
        visible && dirty
    }
}

fn load_config(db: &Db) -> Result<Value> {
    config::config(
        db,
        &Config::Get {
            role: None,
            resolved: false,
            options: false,
        },
    )
}

fn set_config(db: &Db, role: Role, profile: Overrides) -> Result<(Value, Agent)> {
    let saved = config::config(db, &Config::Set { role, profile })?;
    let resolved = config::resolve(db, role, &Overrides::default())?;
    Ok((saved, resolved))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_choices_cover_models_custom_entries_and_provider_efforts() {
        let agy = models::parse_agy_models(
            "gemini-pro\tGemini Pro\nbad slug\tIgnored\n\tNoSlug\nfast\tFast Model\n",
        );
        assert_eq!(agy.len(), 2);
        assert_eq!(agy[0].id, "gemini-pro");
        assert_eq!(agy[0].label, "Gemini Pro");

        let codex = models::parse_codex_models(
            r#"{"models":[
                {"slug":"gpt-5","display_name":"GPT-5","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"unknown"}]},
                {"slug":"hidden","visibility":"hide"}
            ]}"#,
        );
        assert_eq!(codex.len(), 1);
        assert_eq!(
            models::effort_choices("codex", Some(&codex[0])),
            ["low", "high"]
        );
        assert!(models::effort_choices("codex", None).contains(&"minimal".to_owned()));

        let mut settings = Settings {
            config: json!({
                "review": {"runner": "codex", "model": "custom-m", "effort": "high"},
                "fix": {"runner": "claude", "model": "", "effort": ""}
            }),
            config_row: 1, // Review · Model
            ..Settings::default()
        };
        settings.models.insert("codex".into(), codex);
        settings.build_config_choices();
        assert_eq!(settings.config_choices[0].label, "Default");
        assert_eq!(
            settings.config_choices[1].value.as_deref(),
            Some("custom-m")
        );
        assert!(settings.config_choices[1].current);
        assert_eq!(settings.config_choices.last().unwrap().value, None);
    }

    #[test]
    fn build_config_choices_covers_runner_and_effort_and_enter_transitions() {
        let mut settings = Settings {
            config: json!({
                "review": {"runner": "codex", "model": "gpt-5", "effort": "high"},
                "fix": {"runner": "claude", "model": "", "effort": ""}
            }),
            ..Settings::default()
        };
        // Runner choices
        settings.config_row = 0;
        settings.build_config_choices();
        assert_eq!(settings.config_choices.len(), models::RUNNERS.len());
        let codex_idx = settings
            .config_choices
            .iter()
            .position(|c| c.value.as_deref() == Some("codex"))
            .unwrap();
        assert!(settings.config_choices[codex_idx].current);

        // Effort choices
        settings.config_row = 2;
        settings.build_config_choices();
        assert_eq!(settings.config_choices[0].label, "Default");
        assert!(
            settings
                .config_choices
                .iter()
                .any(|c| c.value.as_deref() == Some("high") && c.current)
        );

        // enter() from Config -> ConfigPick preselects current
        let mut profiles = Profiles::default();
        let mut msg = String::new();
        settings.pos = 1; // Review · Model
        settings.enter(&mut profiles, &mut msg).unwrap();
        assert!(settings.panel == Panel::ConfigPick);
        assert_eq!(settings.pos, 1); // custom "gpt-5" inserted at index 1

        // enter() on "Custom model…" -> ModelEdit
        settings.pos = settings.config_choices.len() - 1;
        settings.enter(&mut profiles, &mut msg).unwrap();
        assert!(settings.panel == Panel::Config);
        assert!(settings.editing());
        assert_eq!(settings.model_edit.as_ref().unwrap().text, "gpt-5");

        // edit_model() strips control chars on paste and cancels on Esc
        settings
            .edit_model(K::Null, Some("-pro\n\t!".into()), &mut profiles, &mut msg)
            .unwrap();
        assert_eq!(settings.model_edit.as_ref().unwrap().text, "gpt-5-pro!");

        msg = "old".into();
        settings
            .edit_model(K::Esc, None, &mut profiles, &mut msg)
            .unwrap();
        assert!(!settings.editing());
        assert!(msg.is_empty());
    }

    #[test]
    fn poll_preserves_selection_in_config_pick_and_respects_visible() {
        let (tx, rx) = mpsc::channel();
        let mut settings = Settings {
            config: json!({
                "review": {"runner": "codex", "model": "gpt-5", "effort": ""},
                "fix": {"runner": "claude", "model": "", "effort": ""}
            }),
            config_row: 1,
            panel: Panel::ConfigPick,
            models_rx: Some(rx),
            models_loading: true,
            ..Settings::default()
        };
        settings.build_config_choices();
        settings.pos = 1; // "gpt-5"

        tx.send((
            "codex".into(),
            vec![
                models::ModelOption {
                    id: "gpt-4".into(),
                    label: "GPT-4".into(),
                    efforts: Vec::new(),
                },
                models::ModelOption {
                    id: "gpt-5".into(),
                    label: "GPT-5".into(),
                    efforts: Vec::new(),
                },
            ],
        ))
        .unwrap();

        // visible == false returns false even though state updated
        assert!(!settings.poll(false));
        assert_eq!(
            settings.config_choices[settings.pos].value.as_deref(),
            Some("gpt-5")
        );

        drop(tx);
        assert!(settings.poll(true));
        assert!(!settings.models_loading);
        assert!(settings.models_rx.is_none());
    }
}
