use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("failed to read action manifest {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to parse action manifest {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: serde_yaml::Error,
    },
}

#[derive(PartialEq, Eq, Hash, Debug, serde::Deserialize)]
pub struct Input {
    pub description: Option<String>,
    #[serde(rename(deserialize = "deprecationMessage"))]
    pub deprecation_message: Option<String>,
    pub default: Option<String>,
    pub required: Option<bool>,
}

#[derive(PartialEq, Eq, Hash, Debug, serde::Deserialize)]
pub struct Output {
    pub description: Option<String>,
}

#[derive(PartialEq, Eq, Hash, Debug, serde::Deserialize)]
pub struct Branding {
    pub icon: Option<String>,
    pub color: Option<String>,
}

#[derive(PartialEq, Eq, Debug, serde::Deserialize)]
pub struct Manifest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub branding: Option<Branding>,

    #[serde(default)]
    pub inputs: HashMap<String, Input>,
    #[serde(default)]
    pub outputs: HashMap<String, Output>,
}

impl Manifest {
    pub fn from_action_yml(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let file = std::fs::File::open(path).map_err(|source| Error::Read {
            path: path.to_path_buf(),
            source,
        })?;
        serde_yaml::from_reader(std::io::BufReader::new(file)).map_err(|source| Error::Parse {
            path: path.to_path_buf(),
            source,
        })
    }
}
