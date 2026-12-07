use crate::{
    config,
    wire::{Clip, ClipKind},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

pub const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_NAME_CHARS: usize = 80;
const MAX_ENTRIES: usize = 128;
const FILENAME: &str = "clipboard-favorites.json";

#[derive(Clone, Deserialize, Serialize)]
pub struct Favorite {
    pub name: String,
    pub text: Arc<str>,
}

impl Favorite {
    pub fn clip(&self) -> Arc<Clip> {
        Arc::new(Clip {
            kind: ClipKind::Text,
            data: self.text.as_bytes().to_vec(),
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && self.name.chars().count() <= MAX_NAME_CHARS,
            "名称须为 1–{MAX_NAME_CHARS} 个字符"
        );
        ensure!(self.text.len() <= MAX_TEXT_BYTES, "每条收藏最多 64 KiB");
        ensure!(!self.text.trim().is_empty(), "请输入片段内容");
        Ok(())
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Favorites {
    entries: Vec<Favorite>,
}

impl Favorites {
    pub fn load(directory: &Path) -> Result<Self> {
        let favorites: Self = config::load(&directory.join(FILENAME))?;
        ensure!(favorites.entries.len() <= MAX_ENTRIES, "收藏条数超过上限");
        for entry in &favorites.entries {
            entry.validate()?;
        }
        Ok(favorites)
    }

    pub fn entries(&self) -> &[Favorite] {
        &self.entries
    }

    pub fn matches(&self, search: &str) -> Vec<usize> {
        let query = search.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                query.is_empty()
                    || entry.name.to_lowercase().contains(&query)
                    || entry.text.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn put(
        &mut self,
        directory: &Path,
        editing: Option<usize>,
        name: &str,
        text: &str,
    ) -> Result<()> {
        let item = Favorite {
            name: name.trim().into(),
            text: text.into(),
        };
        item.validate()?;
        let mut updated = self.clone();
        if let Some(index) = editing {
            *updated.entries.get_mut(index).context("收藏不存在")? = item;
        } else {
            ensure!(
                updated.entries.len() < MAX_ENTRIES,
                "收藏已达 {MAX_ENTRIES} 条上限"
            );
            updated.entries.insert(0, item);
        }
        self.persist(directory, updated)
    }

    pub fn remove(&mut self, directory: &Path, index: usize) -> Result<()> {
        ensure!(index < self.entries.len(), "收藏不存在");
        let mut updated = self.clone();
        updated.entries.remove(index);
        self.persist(directory, updated)
    }

    fn persist(&mut self, directory: &Path, updated: Self) -> Result<()> {
        config::save(&directory.join(FILENAME), &updated).context("无法保存剪贴板收藏")?;
        *self = updated;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::History;

    #[test]
    fn favorites_survive_history_clear_and_keep_exact_text() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut favorites = Favorites::load(directory.path())?;
        let text = "  SELECT *\nFROM devices;\n";
        favorites.put(directory.path(), None, "  查设备  ", text)?;
        let mut history = History::default();
        assert!(history.record("local".into(), favorites.entries()[0].clip(), 1, None));
        history.entries.clear();
        config::save(&directory.path().join("clipboard.json"), &history)?;

        let mut loaded = Favorites::load(directory.path())?;
        assert_eq!(loaded.entries()[0].name, "查设备");
        assert_eq!(loaded.entries()[0].clip().data, text.as_bytes());
        assert_eq!(loaded.matches(" 查设备 "), vec![0]);
        assert_eq!(loaded.matches("select"), vec![0]);
        assert!(loaded.matches("missing").is_empty());
        loaded.put(directory.path(), Some(0), "新名称", text)?;
        assert_eq!(
            Favorites::load(directory.path())?.entries()[0].name,
            "新名称"
        );
        loaded.remove(directory.path(), 0)?;
        assert!(Favorites::load(directory.path())?.entries().is_empty());
        Ok(())
    }

    #[test]
    fn failed_edits_leave_previous_favorites_intact() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut favorites = Favorites::load(directory.path())?;
        favorites.put(directory.path(), None, "原片段", "keep")?;
        assert!(
            favorites
                .put(directory.path(), Some(0), "", "replace")
                .is_err()
        );
        assert!(
            favorites
                .remove(&directory.path().join(FILENAME), 0)
                .is_err()
        );
        assert_eq!(favorites.entries()[0].text.as_ref(), "keep");
        assert_eq!(
            Favorites::load(directory.path())?.entries()[0]
                .text
                .as_ref(),
            "keep"
        );
        Ok(())
    }
}
