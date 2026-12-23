//! Components proposed from the Dockerfiles of a branch. Nothing here reads
//! Git: the caller lists the files of the commit and reads the Dockerfiles,
//! so the rules are tested on plain values.
//!
//! Dockerfile syntax (instructions, escape directive, line continuation,
//! `EXPOSE`, `COPY`, `ADD`, stages):
//! <https://docs.docker.com/reference/dockerfile/>

use std::collections::HashSet;

use serde::Serialize;

/// Most components proposed for one branch.
pub(crate) const MAX_PROPOSALS: usize = 32;
/// Largest Dockerfile read; a larger one is proposed without a port.
pub(crate) const MAX_DOCKERFILE: u64 = 64 * 1024;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Proposal {
    pub(crate) name: String,
    pub(crate) context: String,
    pub(crate) dockerfile: String,
    pub(crate) port: Option<u16>,
}

/// Folders whose Dockerfiles belong to dependencies, never to the project.
const IGNORED: [&str; 3] = ["node_modules", "vendor", ".git"];
/// Longest proposed name.
const MAX_NAME: usize = 50;

/// The Dockerfiles of `files` that become proposals, shallowest first, then
/// in path order, at most [`MAX_PROPOSALS`].
pub(crate) fn dockerfiles(files: &[String]) -> Vec<&str> {
    let mut found: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .filter(|path| is_dockerfile(path))
        .collect();
    found.sort_unstable_by(|a, b| depth(a).cmp(&depth(b)).then_with(|| a.cmp(b)));
    found.dedup();
    found.truncate(MAX_PROPOSALS);
    found
}

/// One proposal per Dockerfile of `files`; `read` returns the content of a
/// Dockerfile, or `None` when it could not be read within the limit.
pub(crate) fn propose(
    files: &[String],
    read: impl Fn(&str) -> Option<String>,
    repository: &str,
) -> Vec<Proposal> {
    let tree = Tree::new(files);
    let mut names = HashSet::new();
    dockerfiles(files)
        .into_iter()
        .map(|path| {
            let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
            let parsed = read(path).map(|text| parse(&text)).unwrap_or_default();
            // A source missing next to the Dockerfile but present at the root
            // means the image is built from the root.
            let from_root = !directory.is_empty()
                && parsed
                    .sources
                    .iter()
                    .any(|source| !tree.contains(directory, source) && tree.contains("", source));
            let context = if directory.is_empty() || from_root {
                "."
            } else {
                directory
            };
            let base = normalize(&base_name(path, repository));
            Proposal {
                name: unique(&mut names, base),
                context: context.to_owned(),
                dockerfile: path.to_owned(),
                port: parsed.port,
            }
        })
        .collect()
}

/// The name of a Dockerfile before normalization: `<x>` for
/// `<x>.Dockerfile`, `<folder>-<x>` for `Dockerfile.<x>`, the folder for
/// `Dockerfile`; the repository stands for the folder at the root.
fn base_name(path: &str, repository: &str) -> String {
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    let folder = directory
        .rsplit('/')
        .next()
        .filter(|last| !last.is_empty())
        .unwrap_or(repository);
    if let Some(prefix) = file.strip_suffix(".Dockerfile") {
        prefix.to_owned()
    } else if let Some(suffix) = file.strip_prefix("Dockerfile.") {
        format!("{folder}-{suffix}")
    } else {
        folder.to_owned()
    }
}

fn is_dockerfile(path: &str) -> bool {
    let (folders, file) = path.rsplit_once('/').unwrap_or(("", path));
    super::git::relative(path)
        && !folders.split('/').any(|folder| IGNORED.contains(&folder))
        && (file == "Dockerfile"
            || file
                .strip_prefix("Dockerfile.")
                .is_some_and(|rest| !rest.is_empty())
            || file
                .strip_suffix(".Dockerfile")
                .is_some_and(|rest| !rest.is_empty()))
}

fn depth(path: &str) -> usize {
    path.bytes().filter(|byte| *byte == b'/').count()
}

/// Every file and folder of a commit.
struct Tree<'a> {
    paths: HashSet<&'a str>,
}

impl<'a> Tree<'a> {
    fn new(files: &'a [String]) -> Self {
        let mut paths = HashSet::new();
        for file in files {
            paths.insert(file.as_str());
            let mut end = file.len();
            while let Some(index) = file[..end].rfind('/') {
                if !paths.insert(&file[..index]) {
                    break;
                }
                end = index;
            }
        }
        Self { paths }
    }

    fn contains(&self, directory: &str, source: &str) -> bool {
        if directory.is_empty() {
            self.paths.contains(source)
        } else {
            self.paths
                .contains(format!("{directory}/{source}").as_str())
        }
    }
}

#[derive(Default)]
struct Parsed {
    port: Option<u16>,
    sources: Vec<String>,
}

fn parse(text: &str) -> Parsed {
    let mut parsed = Parsed::default();
    for instruction in instructions(text) {
        let (keyword, arguments) = instruction
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((instruction.trim(), ""));
        match keyword.to_ascii_uppercase().as_str() {
            // Each stage starts without the ports of the previous one.
            "FROM" => parsed.port = None,
            "EXPOSE" => parsed.port = first_port(arguments),
            "COPY" | "ADD" => parsed.sources.extend(copy_sources(arguments)),
            _ => {}
        }
    }
    parsed
}

/// The logical instructions of a Dockerfile: comment lines dropped, lines
/// ending with the escape character joined, here-document bodies skipped.
fn instructions(text: &str) -> Vec<String> {
    let escape = escape_character(text);
    let mut lines = text.lines();
    let mut instructions = Vec::new();
    let mut current = String::new();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || current.is_empty() && trimmed.is_empty() {
            continue;
        }
        let body = line.trim_end();
        if let Some(joined) = body.strip_suffix(escape) {
            current.push_str(joined);
            current.push(' ');
            continue;
        }
        current.push_str(body);
        for (delimiter, tabs) in heredocs(&current) {
            for line in lines.by_ref() {
                let line = if tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if line == delimiter {
                    break;
                }
            }
        }
        instructions.push(std::mem::take(&mut current));
    }
    if !current.trim().is_empty() {
        instructions.push(current);
    }
    instructions
}

/// The escape character set by a parser directive at the top of the file.
fn escape_character(text: &str) -> char {
    for line in text.lines() {
        let Some(directive) = line.trim().strip_prefix('#') else {
            break;
        };
        let Some((key, value)) = directive.split_once('=') else {
            break;
        };
        if key.trim().eq_ignore_ascii_case("escape") && value.trim() == "`" {
            return '`';
        }
    }
    '\\'
}

/// The delimiters of the here-documents an instruction opens (`<<EOF`,
/// `<<-EOF`, `<<"EOF"`), with whether leading tabs are stripped.
fn heredocs(instruction: &str) -> Vec<(String, bool)> {
    instruction
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("<<"))
        .filter_map(|word| {
            let (word, tabs) = match word.strip_prefix('-') {
                Some(word) => (word, true),
                None => (word, false),
            };
            let word = word.trim_matches(|c| c == '"' || c == '\'');
            let delimiter: String = word
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            (!delimiter.is_empty()).then_some((delimiter, tabs))
        })
        .collect()
}

/// The first numeric port of an `EXPOSE`: `8080/tcp` is 8080, a range gives
/// its first port, a variable is skipped.
fn first_port(arguments: &str) -> Option<u16> {
    arguments.split_whitespace().find_map(|word| {
        let port = word.split('/').next()?.split('-').next()?;
        port.parse::<u16>().ok().filter(|port| *port != 0)
    })
}

/// The local sources of a `COPY` or `ADD`, relative to its context. Copies
/// from a stage or an image, globs, variables, URLs and here-documents are
/// left out.
fn copy_sources(arguments: &str) -> Vec<String> {
    let words: Vec<&str> = arguments.split_whitespace().collect();
    let flags = words
        .iter()
        .take_while(|word| word.starts_with("--"))
        .count();
    if words[..flags].iter().any(|flag| flag.starts_with("--from")) {
        return Vec::new();
    }
    let rest = words[flags..].join(" ");
    let operands: Vec<String> = if rest.starts_with('[') {
        serde_json::from_str(&rest).unwrap_or_default()
    } else {
        words[flags..]
            .iter()
            .map(|word| (*word).to_owned())
            .collect()
    };
    let Some((_, sources)) = operands.split_last() else {
        return Vec::new();
    };
    sources
        .iter()
        .filter_map(|source| local_source(source))
        .collect()
}

fn local_source(source: &str) -> Option<String> {
    if source.starts_with("<<")
        || source.contains("://")
        || source.starts_with("git@")
        || source.contains(['*', '?', '[', '$'])
    {
        return None;
    }
    // Docker reads sources from the root of the context and drops `..`.
    let path = source
        .split('/')
        .filter(|part| !matches!(*part, "" | "." | ".."))
        .collect::<Vec<_>>()
        .join("/");
    (!path.is_empty()).then_some(path)
}

/// `value` reduced to `[a-z0-9-]`, without leading, trailing or doubled `-`.
fn normalize(value: &str) -> String {
    let mut name = String::new();
    for character in value.chars().map(|c| c.to_ascii_lowercase()) {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            name.push(character);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(MAX_NAME);
    let name = name.trim_end_matches('-');
    if name.is_empty() {
        "app".to_owned()
    } else {
        name.to_owned()
    }
}

fn unique(names: &mut HashSet<String>, base: String) -> String {
    let name = if names.contains(&base) {
        (2..)
            .map(|suffix| format!("{base}-{suffix}"))
            .find(|candidate| !names.contains(candidate))
            .unwrap_or(base)
    } else {
        base
    };
    names.insert(name.clone());
    name
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn run(files: &[(&str, &str)], repository: &str) -> Vec<Proposal> {
        let contents: HashMap<String, String> = files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect();
        let paths: Vec<String> = files.iter().map(|(path, _)| (*path).to_owned()).collect();
        propose(&paths, |path| contents.get(path).cloned(), repository)
    }

    fn proposal(name: &str, context: &str, dockerfile: &str, port: Option<u16>) -> Proposal {
        Proposal {
            name: name.to_owned(),
            context: context.to_owned(),
            dockerfile: dockerfile.to_owned(),
            port,
        }
    }

    #[test]
    fn a_monorepo_gets_one_component_per_dockerfile() {
        let proposals = run(
            &[
                ("package.json", "{}"),
                ("pnpm-lock.yaml", ""),
                (
                    "apps/api/Dockerfile",
                    "FROM rust:1 AS build\nCOPY Cargo.toml src ./\nRUN cargo build\n\
                     FROM debian\nCOPY --from=build /app/api /usr/local/bin/api\nEXPOSE 8080/tcp\n",
                ),
                ("apps/api/Cargo.toml", ""),
                ("apps/api/src/main.rs", ""),
                (
                    "apps/web/Dockerfile",
                    "FROM node:22\nCOPY package.json pnpm-lock.yaml ./\nRUN pnpm install\nEXPOSE 3000\n",
                ),
                ("apps/web/index.ts", ""),
            ],
            "hotel-vaulnaire",
        );
        assert_eq!(
            proposals,
            [
                proposal("api", "apps/api", "apps/api/Dockerfile", Some(8080)),
                proposal("web", ".", "apps/web/Dockerfile", Some(3000)),
            ]
        );
    }

    #[test]
    fn dockerfile_names_and_ignored_folders() {
        let proposals = run(
            &[
                ("Dockerfile", "FROM nginx\nEXPOSE 80"),
                ("Dockerfile.dev", "FROM nginx"),
                (
                    "docker/worker.Dockerfile",
                    "FROM alpine\nCOPY worker.sh /\n",
                ),
                ("worker.sh", ""),
                ("node_modules/x/Dockerfile", "FROM node"),
                ("apps/web/node_modules/y/Dockerfile", "FROM node"),
                ("vendor/z/Dockerfile", "FROM go"),
                (".git/Dockerfile", "FROM go"),
                ("docs/Dockerfile.md.bak/readme", ""),
                ("notes/MyDockerfile", "FROM go"),
                ("dockerfile", "FROM go"),
                ("odd path/Dockerfile", "FROM go"),
            ],
            "auberge_marnegrise",
        );
        assert_eq!(
            proposals,
            [
                proposal("auberge-marnegrise", ".", "Dockerfile", Some(80)),
                proposal("auberge-marnegrise-dev", ".", "Dockerfile.dev", None),
                proposal("worker", ".", "docker/worker.Dockerfile", None),
            ]
        );
    }

    #[test]
    fn only_the_last_stage_exposes_the_port() {
        let port = |text: &str| run(&[("Dockerfile", text)], "app")[0].port;
        assert_eq!(
            port("FROM a\nEXPOSE 9000\nFROM b\nEXPOSE 8080 9090/udp\n"),
            Some(8080)
        );
        assert_eq!(port("FROM a\nEXPOSE 9000\nFROM b\nRUN true\n"), None);
        assert_eq!(port("FROM a\nEXPOSE 8080\nEXPOSE $PORT\n"), None);
        assert_eq!(port("FROM a\nEXPOSE ${PORT} 7000\n"), Some(7000));
        assert_eq!(port("from a\nexpose 5000-5010/tcp\n"), Some(5000));
        assert_eq!(port("FROM a\nEXPOSE 0 70000 4000\n"), Some(4000));
        assert_eq!(
            port("FROM a\n# EXPOSE 1000\nEXPOSE \\\n  6000\n"),
            Some(6000)
        );
        assert_eq!(
            port("# escape=`\nFROM a\nEXPOSE `\n  6100\nRUN dir c:\\\nEXPOSE 7100\n"),
            Some(7100)
        );
        assert_eq!(
            port("# syntax=docker/dockerfile:1\n# escape=`\nFROM a\nEXPOSE `\n  6100\n"),
            Some(6100)
        );
        assert_eq!(
            port("FROM a\nRUN <<EOF\nEXPOSE 1234\nEOF\nEXPOSE 4321\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nCOPY <<-EOT /etc/x\n\tFROM b\n\tEOT\nEXPOSE 4321\n"),
            Some(4321)
        );
    }

    #[test]
    fn the_context_moves_to_the_root_only_for_files_found_there() {
        let context = |dockerfile: &str, extra: &[(&str, &str)]| {
            let mut files = vec![
                ("svc/Dockerfile", dockerfile),
                ("go.mod", ""),
                ("svc/main.go", ""),
            ];
            files.extend_from_slice(extra);
            run(&files, "app")[0].context.clone()
        };
        assert_eq!(context("FROM a\nCOPY main.go .\n", &[]), "svc");
        assert_eq!(context("FROM a\nCOPY missing.txt .\n", &[]), "svc");
        assert_eq!(context("FROM a\ncopy go.mod ./\n", &[]), ".");
        assert_eq!(context("FROM a\nADD ./go.mod /src/\n", &[]), ".");
        assert_eq!(context("FROM a\nCOPY [\"go.mod\", \"/src/\"]\n", &[]), ".");
        assert_eq!(context("FROM a\nCOPY --chown=1:1 go.mod /src/\n", &[]), ".");
        assert_eq!(
            context("FROM a\nCOPY --from=build go.mod /src/\n", &[]),
            "svc"
        );
        assert_eq!(context("FROM a\nCOPY *.mod /src/\n", &[]), "svc");
        assert_eq!(context("FROM a\nCOPY $FILE /src/\n", &[]), "svc");
        assert_eq!(context("FROM a\nCOPY <<EOF /src/\nx\nEOF\n", &[]), "svc");
        assert_eq!(
            context("FROM a\nADD https://example.test/go.mod /src/\n", &[]),
            "svc"
        );
        assert_eq!(
            context("FROM a\nCOPY lib /src/lib\n", &[("lib/a.go", "")]),
            "."
        );
        assert_eq!(
            context(
                "FROM a\nCOPY lib /src/lib\n",
                &[("lib/a.go", ""), ("svc/lib/b.go", "")]
            ),
            "svc"
        );
        assert_eq!(
            context("FROM a\nCOPY \\\n  go.mod \\\n  main.go /src/\n", &[]),
            "."
        );
    }

    #[test]
    fn names_are_normalized_and_unique() {
        let proposals = run(
            &[
                ("apps/api/Dockerfile", "FROM a"),
                ("services/api/Dockerfile", "FROM a"),
                ("services/api-2/Dockerfile", "FROM a"),
                ("tools/Admin_UI.v2/Dockerfile", "FROM a"),
                ("apps/api/Dockerfile.dev", "FROM a"),
                ("apps/api/Dockerfile.Prod_EU", "FROM a"),
                ("apps/api/Worker.v2.Dockerfile", "FROM a"),
                ("apps/web/Dockerfile.dev", "FROM a"),
                ("apps/web/api.Dockerfile", "FROM a"),
            ],
            "app",
        );
        let names: Vec<&str> = proposals.iter().map(|p| p.name.as_str()).collect();
        // `services/api-2/` sorts before `services/api/` and keeps its name.
        assert_eq!(
            names,
            [
                "api",
                "api-prod-eu",
                "api-dev",
                "worker-v2",
                "web-dev",
                "api-2",
                "api-2-2",
                "api-3",
                "admin-ui-v2"
            ]
        );
        assert_eq!(
            proposals
                .iter()
                .map(|p| p.dockerfile.as_str())
                .collect::<Vec<_>>(),
            [
                "apps/api/Dockerfile",
                "apps/api/Dockerfile.Prod_EU",
                "apps/api/Dockerfile.dev",
                "apps/api/Worker.v2.Dockerfile",
                "apps/web/Dockerfile.dev",
                "apps/web/api.Dockerfile",
                "services/api-2/Dockerfile",
                "services/api/Dockerfile",
                "tools/Admin_UI.v2/Dockerfile"
            ]
        );
        let long = format!("{}/Dockerfile", "x".repeat(70));
        let proposals = propose(&[long, "__/Dockerfile".to_owned()], |_| None, "app");
        assert_eq!(proposals[0].name, "app");
        assert_eq!(proposals[1].name, "x".repeat(50));
    }

    #[test]
    fn at_most_thirty_two_proposals_shallowest_first() {
        let mut files: Vec<String> = (0..40)
            .map(|index| format!("services/s{index:02}/Dockerfile"))
            .collect();
        files.push("Dockerfile".to_owned());
        let proposals = propose(&files, |_| Some("FROM a".to_owned()), "app");
        assert_eq!(proposals.len(), MAX_PROPOSALS);
        assert_eq!(proposals[0].dockerfile, "Dockerfile");
        assert_eq!(proposals[1].dockerfile, "services/s00/Dockerfile");
        assert_eq!(dockerfiles(&files).len(), MAX_PROPOSALS);
    }

    #[test]
    fn an_unread_dockerfile_is_proposed_without_a_port() {
        let files = vec!["api/Dockerfile".to_owned()];
        assert_eq!(
            propose(&files, |_| None, "app"),
            [proposal("api", "api", "api/Dockerfile", None)]
        );
    }

    #[test]
    fn proposals_serialize_in_camel_case() {
        let value =
            serde_json::to_value(proposal("web", ".", "web/Dockerfile", Some(3000))).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"name": "web", "context": ".", "dockerfile": "web/Dockerfile", "port": 3000})
        );
    }
}
