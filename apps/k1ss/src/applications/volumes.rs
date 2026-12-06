use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Configuration, Error, configuration::Kind};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Volume {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) size_mib: u32,
    pub(super) mount: Option<Mount>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Mount {
    pub(super) component_id: Uuid,
    pub(super) path: String,
    pub(super) read_only: bool,
}

impl Configuration {
    pub(super) fn validate_volumes(&mut self) -> Result<(), Error> {
        if self.volumes.len() > 20 {
            return Err(Error::Invalid(
                "An application can define at most 20 volumes",
            ));
        }
        let mut ids = HashSet::new();
        let mut mounts = HashSet::new();
        for volume in &mut self.volumes {
            super::configuration::validate_name(&mut volume.name)?;
            if volume.id.is_nil()
                || !ids.insert(volume.id)
                || !(1..=1_048_576).contains(&volume.size_mib)
            {
                return Err(Error::Invalid(
                    "A volume needs a unique ID and a size from 1 to 1048576 MiB",
                ));
            }
            let Some(mount) = &volume.mount else {
                continue;
            };
            let component = self
                .components
                .iter()
                .find(|component| component.id == mount.component_id)
                .ok_or(Error::Invalid(
                    "A volume mount references a missing component",
                ))?;
            if !valid_mount_path(&mount.path)
                || !mounts.insert((mount.component_id, mount.path.as_str()))
            {
                return Err(Error::Invalid(
                    "Use a unique absolute volume mount path other than /",
                ));
            }
            if component.kind != Kind::Stateful
                || component.replicas > 1
                || self.environments.iter().any(|environment| {
                    environment
                        .overrides
                        .get(&component.id)
                        .and_then(|value| value.replicas)
                        .is_some_and(|replicas| replicas > 1)
                })
            {
                return Err(Error::Invalid(
                    "Local volumes require a Stateful component with at most one replica",
                ));
            }
        }
        Ok(())
    }
}

fn valid_mount_path(path: &str) -> bool {
    path.len() <= 256
        && path.strip_prefix('/').is_some_and(|relative| {
            relative.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && !segment
                        .chars()
                        .any(|character| character.is_whitespace() || character.is_control())
            })
        })
}
