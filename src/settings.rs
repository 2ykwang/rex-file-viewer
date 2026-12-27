//! What the user has set, in a file that they may also edit.

use std::path::PathBuf;
use std::{fs, io};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::system;
use crate::ui::ListShare;

/// Shares of the window, from 0 to 1.
const LIST_WIDTH: &str = "list_width";
const LIST_HEIGHT: &str = "list_height";

pub struct Settings {
    folder: PathBuf,
}

impl Settings {
    /// In the user's folder for settings. There is none without a home folder.
    pub fn of_user() -> Option<Self> {
        system::own_folder("XDG_CONFIG_HOME", ".config").map(Self::in_folder)
    }

    pub fn in_folder(folder: PathBuf) -> Self {
        Self { folder }
    }

    pub fn list_share(&self) -> Result<ListShare> {
        let settings = self.read()?;
        let share = |name| Some(settings.get(name)?.as_f64()? as f32);
        Ok(ListShare {
            of_width: share(LIST_WIDTH),
            of_height: share(LIST_HEIGHT),
        })
    }

    /// Changes only what `share` has, as the user or another window may have changed the rest.
    pub fn keep_list_share(&self, share: ListShare) -> Result<()> {
        let mut settings = self.read()?;
        for (name, share) in [(LIST_WIDTH, share.of_width), (LIST_HEIGHT, share.of_height)] {
            if let Some(share) = share {
                // Three digits are enough to put the line back in the same column.
                let share = (f64::from(share) * 1000.0).round() / 1000.0;
                settings.insert(name.to_owned(), share.into());
            }
        }
        let text = serde_json::to_string_pretty(&settings)? + "\n";
        // Written in place, since the file can be a link.
        let written = fs::create_dir_all(&self.folder).and_then(|()| fs::write(self.file(), text));
        written.context("config.json can't be written")
    }

    fn file(&self) -> PathBuf {
        self.folder.join("config.json")
    }

    fn read(&self) -> Result<Map<String, Value>> {
        let problem = "config.json can't be read";
        match fs::read(self.file()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
            text => serde_json::from_slice(&text.context(problem)?).context(problem),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_new_size_is_kept_and_the_rest_of_the_file_stays() {
        let folder = tempfile::tempdir().unwrap();
        let settings = Settings::in_folder(folder.path().join("config"));
        assert_eq!(settings.list_share().unwrap(), ListShare::default());
        let width = ListShare {
            of_width: Some(1.0 / 3.0),
            of_height: None,
        };
        settings.keep_list_share(width).unwrap();
        assert_eq!(settings.list_share().unwrap().of_width, Some(0.333));

        let linked = folder.path().join("dotfiles.json");
        fs::write(&linked, r#"{"z": [1], "list_width": 0.5, "a": "b"}"#).unwrap();
        fs::remove_file(settings.file()).unwrap();
        symlink(&linked, settings.file()).unwrap();
        let height = ListShare {
            of_width: None,
            of_height: Some(0.25),
        };
        settings.keep_list_share(height).unwrap();
        let text = fs::read_to_string(&linked).unwrap();
        let text: String = text.split_whitespace().collect();
        assert_eq!(
            text,
            r#"{"z":[1],"list_width":0.5,"a":"b","list_height":0.25}"#
        );
    }

    #[test]
    fn a_file_with_a_mistake_is_not_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let settings = Settings::in_folder(folder.path().to_owned());
        let mistake = r#"{"list_width": 0.5,}"#;
        fs::write(settings.file(), mistake).unwrap();
        assert!(settings.list_share().is_err());
        let share = ListShare {
            of_width: Some(0.3),
            of_height: None,
        };
        assert!(settings.keep_list_share(share).is_err());
        assert_eq!(fs::read_to_string(settings.file()).unwrap(), mistake);
    }
}
