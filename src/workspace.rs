//! Workspace-level README generation and checking for embedding in an xtask.

mod wrap;

use crate::{config, generate, options::CmdOptions, resolve_options, update};
use cargo_metadata::{MetadataCommand, Package};
use cargo_rdme::transform::{IntralinksConfig, IntralinksDocsConfig};
use clap::{Args, ValueEnum};
use std::path::{Path, PathBuf};

/// Generate or check documentation for selected workspace members.
#[derive(Debug, Args)]
pub struct RdmeArgs {
    /// Generate READMEs or check their freshness.
    #[arg(value_enum)]
    mode: Mode,
    /// Process a named package (repeatable). Defaults to the enclosing member.
    #[arg(short = 'p', long = "package", value_name = "NAME")]
    packages: Vec<String>,
    /// Select all members whose README contains cargo-rdme markers.
    #[arg(long, conflicts_with = "packages")]
    all: bool,
    /// Wrap generated paragraphs at this many columns.
    #[arg(long, default_value_t = 100)]
    width: usize,
    /// Permit generation to overwrite uncommitted README changes.
    #[arg(long)]
    force: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Mode {
    Gen,
    Check,
}

/// A workspace member whose README could not be generated or checked.
#[derive(Debug, thiserror::Error)]
#[error("{package}: {source}")]
pub struct PackageFailure {
    /// Cargo package name.
    pub package: String,
    /// Error returned while processing this member.
    pub source: crate::Error,
}

/// Workspace setup, selection, or batch failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Cargo could not describe the workspace.
    #[error(transparent)]
    Metadata(#[from] cargo_metadata::Error),
    /// The workspace configuration is invalid or unreadable.
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    /// No workspace member encloses the supplied directory.
    #[error("{} is not inside a workspace crate, pass --package or --all", .0.display())]
    NoMember(PathBuf),
    /// The selected name does not identify a member.
    #[error("no workspace crate is named `{0}`")]
    UnknownMember(String),
    /// One or more members failed; their individual diagnostics have been printed.
    #[error("{} of {total} READMEs failed", .failures.len())]
    Batch {
        /// Errors for unsuccessful members in processing order.
        failures: Vec<PackageFailure>,
        /// Number of selected members.
        total: usize,
    },
}

impl RdmeArgs {
    /// Run relative to the supplied invocation directory, reporting diagnostics to stderr.
    pub fn run(&self, manifest: &Path, cwd: &Path) -> Result<(), Error> {
        let metadata = MetadataCommand::new()
            .current_dir(cwd)
            .manifest_path(manifest)
            .no_deps()
            .exec()?;
        let path = metadata
            .workspace_root
            .join(config::CONFIG_FILE_NAME)
            .into_std_path_buf();
        let defaults = match config::read_config_file(&path, |w| {
            eprintln!("warning: {}: {w}", path.display());
        }) {
            Ok(cfg) => cfg.intralinks.unwrap_or_default(),
            Err(config::ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                IntralinksConfig::default()
            }
            Err(err) => return Err(err.into()),
        };
        let members = metadata.workspace_packages();
        let selected = if self.all {
            members
                .into_iter()
                .filter(|p| {
                    let readme = directory(p).join(
                        p.readme
                            .as_deref()
                            .map_or(Path::new("README.md"), |s| s.as_std_path()),
                    );
                    std::fs::read_to_string(readme).is_ok_and(|s| s.contains("<!-- cargo-rdme"))
                })
                .collect()
        } else if self.packages.is_empty() {
            let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
            vec![
                members
                    .into_iter()
                    .filter_map(|p| {
                        let dir = dunce::canonicalize(directory(p)).ok()?;
                        cwd.starts_with(&dir)
                            .then_some((dir.components().count(), p))
                    })
                    .max_by_key(|(depth, _)| *depth)
                    .ok_or(Error::NoMember(cwd))?
                    .1,
            ]
        } else {
            self.packages
                .iter()
                .map(|name| {
                    members
                        .iter()
                        .copied()
                        .find(|p| p.name.as_str() == name)
                        .ok_or_else(|| Error::UnknownMember(name.clone()))
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut failures = Vec::new();
        for p in &selected {
            match self.process(p, &defaults) {
                Ok(update::Outcome::Updated) => eprintln!("updated: {}", p.name),
                Ok(update::Outcome::UpToDate) => (),
                Err(e) => {
                    let failure = PackageFailure {
                        package: p.name.to_string(),
                        source: e,
                    };
                    eprintln!("error: {failure}");
                    if matches!(failure.source, crate::Error::CheckReadmeMismatch(_)) {
                        eprintln!("  run `cargo xtask rdme gen -p {}` to update it", p.name);
                    }
                    failures.push(failure);
                }
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Batch {
                failures,
                total: selected.len(),
            })
        }
    }

    fn process(
        &self,
        p: &Package,
        defaults: &IntralinksConfig,
    ) -> Result<update::Outcome, crate::Error> {
        let opts = CmdOptions {
            manifest_path: Some(p.manifest_path.clone().into_std_path_buf()),
            ..Default::default()
        };
        let warn = |w: &str| eprintln!("warning: {}: {w}", p.name);
        let mut opts = resolve_options(opts, directory(p), warn)?;
        inherit(&mut opts.intralinks, defaults);
        let mut output = generate::generate(&opts, directory(p))?;
        for warning in &output.warnings {
            warn(warning);
        }
        if let Ok(text) = std::str::from_utf8(&output.rendered) {
            output.rendered = wrap::readme(text, self.width).into_bytes();
        }
        match self.mode {
            Mode::Check => update::check(&output, true),
            Mode::Gen => update::write(&output, self.force),
        }
    }
}

fn directory(p: &Package) -> &Path {
    p.manifest_path
        .parent()
        .expect("Cargo manifest has a directory")
        .as_std_path()
}

fn inherit(local: &mut IntralinksConfig, root: &IntralinksConfig) {
    if local.docs == IntralinksDocsConfig::default() {
        local.docs.clone_from(&root.docs);
    }
    local.features = local.features.take().or_else(|| root.features.clone());
    local.rustdoc_toolchain = local
        .rustdoc_toolchain
        .take()
        .or_else(|| root.rustdoc_toolchain.clone());
    local.no_default_features = local.no_default_features.or(root.no_default_features);
    local.all_features = local.all_features.or(root.all_features);
    local.strip_links = local.strip_links.or(root.strip_links);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_defaults_fill_gaps_but_preserve_explicit_false() {
        let root = IntralinksConfig {
            docs: IntralinksDocsConfig::Flat {
                base_url: "https://example.org/api".into(),
            },
            strip_links: Some(true),
            features: Some(vec!["optional".into()]),
            ..Default::default()
        };
        let mut member = IntralinksConfig {
            strip_links: Some(false),
            ..Default::default()
        };
        inherit(&mut member, &root);
        assert_eq!(member.strip_links, Some(false));
        assert_eq!(member.docs, root.docs);
        assert_eq!(member.features, root.features);
    }
}
