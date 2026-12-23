//! Components proposed from the Dockerfiles of a branch. Nothing here reads
//! Git: the caller lists the files of the commit and reads the Dockerfiles,
//! so the rules are tested on plain values.
//!
//! Dockerfile syntax (instructions, escape directive, line continuation,
//! `EXPOSE`, `COPY`, `ADD`, stages, here-documents):
//! <https://docs.docker.com/reference/dockerfile/>. The parser drops a
//! byte-order mark, skips blank lines inside a continuation, and opens
//! here-documents only in `RUN`, `COPY` and `ADD`:
//! <https://github.com/moby/buildkit/blob/master/frontend/dockerfile/parser/parser.go>

use std::collections::{HashMap, HashSet};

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
            // A source missing next to the Dockerfile but present at the root,
            // or a path naming the Dockerfile's own folder, means the image is
            // built from the root.
            let from_root =
                !directory.is_empty()
                    && (parsed.sources.iter().any(|source| {
                        !tree.contains(directory, source) && tree.contains("", source)
                    }) || parsed
                        .paths
                        .iter()
                        .any(|path| names_folder(path, directory)));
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
    /// Words holding a `/` in `COPY`, `ADD`, `RUN` and `WORKDIR`.
    paths: Vec<String>,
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
            "COPY" | "ADD" => {
                parsed.sources.extend(copy_sources(arguments));
                parsed.paths.extend(path_words(arguments));
            }
            "RUN" | "WORKDIR" => parsed.paths.extend(path_words(arguments)),
            _ => {}
        }
    }
    parsed
}

/// Whether `path`, a word of the Dockerfile, names `folder`: a relative
/// path that starts with it (`apps/web`, `./apps/web/src`), or an absolute
/// path that holds it (`/app/apps/web`) when it has two segments or more, as
/// a one-segment folder such as `/app` is too common a container path.
fn names_folder(path: &str, folder: &str) -> bool {
    if let Some(absolute) = path.strip_prefix('/') {
        folder.contains('/') && format!("/{absolute}/").contains(&format!("/{folder}/"))
    } else {
        let relative = path.trim_start_matches("./");
        relative == folder
            || relative
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// The words of an instruction that hold a `/`, split on whitespace, quotes
/// and shell or JSON punctuation (`--filter=./apps/web`, `["apps/web", ...]`),
/// then on `:` (`PATH=/bin:/app/apps/web/bin`). URLs and `git@` remotes are
/// not paths.
fn path_words(arguments: &str) -> impl Iterator<Item = String> + '_ {
    arguments
        .split(|c: char| c.is_whitespace() || "\"'=,;&|()[]{}<>".contains(c))
        .filter(|word| !word.contains("://") && !word.starts_with("git@"))
        .flat_map(|word| word.split(':'))
        .filter(|word| word.contains('/'))
        .map(str::to_owned)
}

/// The logical instructions of a Dockerfile: a leading byte-order mark
/// dropped, comment and blank lines dropped (inside a continuation too),
/// lines ending with the escape character joined, here-document bodies
/// skipped.
fn instructions(text: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let escape = escape_character(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut index = 0;
    let mut instructions = Vec::new();
    let mut current = String::new();
    let mut ends: Option<HeredocEnds> = None;
    while let Some(line) = lines.get(index) {
        index += 1;
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        let body = line.trim_end();
        if let Some(joined) = body.strip_suffix(escape) {
            current.push_str(joined);
            current.push(' ');
            continue;
        }
        current.push_str(body);
        let opened = heredocs(&current);
        if !opened.is_empty() {
            index = ends
                .get_or_insert_with(|| HeredocEnds::new(&lines))
                .skip(&opened, index);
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

/// The lines of a Dockerfile that can end a here-document, indexed once so
/// each opener finds its end in one lookup and the parse stays linear: by
/// line as written, and without its leading tabs for `<<-`.
struct HeredocEnds<'a> {
    exact: HashMap<&'a str, Vec<usize>>,
    tabbed: HashMap<&'a str, Vec<usize>>,
}

impl<'a> HeredocEnds<'a> {
    fn new(lines: &[&'a str]) -> Self {
        let mut exact: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut tabbed: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, line) in lines.iter().enumerate() {
            exact.entry(line).or_default().push(index);
            tabbed
                .entry(line.trim_start_matches('\t'))
                .or_default()
                .push(index);
        }
        Self { exact, tabbed }
    }

    /// The index of the first line after the bodies of `opened`, read from
    /// `index`. A delimiter never found is not a here-document: Docker
    /// refuses the file, and the lines stay read as instructions.
    fn skip(&self, opened: &[Heredoc], mut index: usize) -> usize {
        for heredoc in opened {
            let lines = if heredoc.tabs {
                &self.tabbed
            } else {
                &self.exact
            };
            let end = lines
                .get(heredoc.delimiter.as_str())
                .and_then(|ends| ends.get(ends.partition_point(|end| *end < index)).copied());
            match end {
                Some(end) => index = end + 1,
                None => break,
            }
        }
        index
    }
}

struct Heredoc {
    delimiter: String,
    /// `<<-`: leading tabs are stripped from the body and the end line.
    tabs: bool,
}

/// The here-documents a `RUN`, `COPY` or `ADD` opens, read as BuildKit does:
/// an unquoted word matching `^(\d*)<<(-?)([^<]*)$` (`<<EOF`, `<<-EOF`,
/// `3<<EOF`, `<<"END-OF-FILE"`), its delimiter the rest of the word with
/// quotes and escapes removed. A `<<` inside quotes or followed by another
/// `<` opens none.
fn heredocs(instruction: &str) -> Vec<Heredoc> {
    let words = shell_words(instruction);
    let opens = words.first().is_some_and(|keyword| {
        ["RUN", "COPY", "ADD"]
            .iter()
            .any(|name| keyword.eq_ignore_ascii_case(name))
    });
    if !opens {
        return Vec::new();
    }
    words
        .iter()
        .filter_map(|word| {
            word.trim_start_matches(|c: char| c.is_ascii_digit())
                .strip_prefix("<<")
        })
        .filter(|word| !word.contains('<'))
        .filter_map(|word| {
            let (word, tabs) = match word.strip_prefix('-') {
                Some(word) => (word, true),
                None => (word, false),
            };
            let delimiter = unquote(word);
            (!delimiter.is_empty()).then_some(Heredoc { delimiter, tabs })
        })
        .collect()
}

/// A shell word with its quotes and escapes removed: `"E"OF` is `EOF`.
fn unquote(word: &str) -> String {
    let mut text = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in word.chars() {
        if escaped {
            escaped = false;
            text.push(character);
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && (character == '"' || character == '\'') {
            quote = Some(character);
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
        } else {
            text.push(character);
        }
    }
    text
}

/// The words of a shell line, split on whitespace outside quotes, quotes and
/// escapes kept as written.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in line.chars() {
        if escaped {
            escaped = false;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && (character == '"' || character == '\'') {
            quote = Some(character);
        } else if character == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote.is_none() && character.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        word.push(character);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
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
    fn a_dockerfile_naming_its_own_folder_is_built_from_the_root() {
        let turbo = "FROM node:22-alpine AS base\n\n\
            FROM base AS builder\n\
            WORKDIR /app\n\
            RUN npm install -g turbo@^2\n\
            COPY . .\n\
            RUN turbo prune web --docker\n\n\
            FROM base AS installer\n\
            WORKDIR /app\n\
            COPY --from=builder /app/out/json/ .\n\
            RUN npm ci\n\
            COPY --from=builder /app/out/full/ .\n\
            RUN npx turbo run build\n\n\
            FROM base AS runner\n\
            WORKDIR /app\n\
            USER node\n\
            COPY --from=installer --chown=node:node /app/apps/web/.next/standalone ./\n\
            COPY --from=installer --chown=node:node /app/apps/web/.next/static ./apps/web/.next/static\n\
            EXPOSE 3000\n\
            CMD [\"node\", \"apps/web/server.js\"]\n";
        let proposals = run(
            &[
                ("package.json", "{}"),
                ("package-lock.json", "{}"),
                ("turbo.json", "{}"),
                ("apps/web/Dockerfile", turbo),
                ("apps/web/package.json", "{}"),
                (
                    "apps/api/Dockerfile",
                    "FROM node:22\nWORKDIR /app\nCOPY . .\nRUN npm ci\nEXPOSE 8080\n",
                ),
                ("apps/api/package.json", "{}"),
            ],
            "auberge-marnegrise",
        );
        assert_eq!(
            proposals,
            [
                proposal("api", "apps/api", "apps/api/Dockerfile", Some(8080)),
                proposal("web", ".", "apps/web/Dockerfile", Some(3000)),
            ]
        );

        let context = |path: &str, text: &str| run(&[(path, text)], "app")[0].context.clone();
        let web = "apps/web/Dockerfile";
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nWORKDIR /repo/apps/web\n"),
            "."
        );
        assert_eq!(
            context(
                web,
                "FROM a\nCOPY . .\nRUN pnpm --filter=./apps/web build\n"
            ),
            "."
        );
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nRUN cd apps/web && make\n"),
            "."
        );
        // A glob is never looked up at the root; only its path names the folder.
        assert_eq!(context(web, "FROM a\nCOPY apps/web/*.json ./\n"), ".");
        assert_eq!(
            context(web, "FROM a\nADD [\"apps/web/x.json\", \"/srv/\"]\n"),
            "."
        );
        assert_eq!(context(web, "FROM a\nRUN sh -c 'ls /app/apps/web'\n"), ".");
        // Only a whole folder path in COPY, ADD, RUN or WORKDIR counts.
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nRUN ls /srv/apps/website\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nRUN ls /srv/myapps/web\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nRUN ls ../apps/web\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nCMD node apps/web/server.js\n"),
            "apps/web"
        );
        assert_eq!(
            context(
                web,
                "FROM a\nCOPY . .\nRUN curl -o x https://host.test/apps/web/x\n"
            ),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nADD git@host.test:x/apps/web.git /src\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nENV PATH=/bin:/app/apps/web/bin\nRUN x\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nCOPY . .\nRUN PATH=/bin:/app/apps/web/bin x\n"),
            "."
        );
        assert_eq!(
            context(web, "FROM a\n# RUN cd apps/web\nCOPY . .\n"),
            "apps/web"
        );
        assert_eq!(
            context(web, "FROM a\nCOPY <<EOF /x\ncd apps/web\nEOF\n"),
            "apps/web"
        );
        // A one-segment folder is too common a container path to count when
        // absolute, and a bare word is not a path.
        assert_eq!(
            context("app/Dockerfile", "FROM a\nWORKDIR /app\nCOPY . /app\n"),
            "app"
        );
        assert_eq!(
            context(
                "web/Dockerfile",
                "FROM a\nCOPY . .\nRUN pnpm --filter web build\n"
            ),
            "web"
        );
        assert_eq!(
            context("web/Dockerfile", "FROM a\nRUN cd web/src && make\n"),
            "."
        );
    }

    #[test]
    fn odd_layouts_keep_the_port() {
        let port = |text: &str| run(&[("Dockerfile", text)], "app")[0].port;
        assert_eq!(port("\u{feff}FROM a\nEXPOSE 80\n"), Some(80));
        assert_eq!(
            port("\u{feff}# escape=`\nFROM a\nEXPOSE `\n  6100\n"),
            Some(6100)
        );
        assert_eq!(port("FROM a\nEXPOSE \\\n\n  6000\n"), Some(6000));
        assert_eq!(
            port("FROM a\nEXPOSE \\\n   \n# note\n\n  6000\n"),
            Some(6000)
        );
        assert_eq!(
            port("FROM a\nRUN sh -c \"cat <<EOF > /x\"\nEXPOSE 4321\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nRUN echo 'a <<EOF b'\nEXPOSE 4321\n"),
            Some(4321)
        );
        assert_eq!(port("FROM a\nRUN cat <<<EOF\nEXPOSE 4321\n"), Some(4321));
        assert_eq!(port("FROM a\nLABEL note <<EOF\nEXPOSE 4321\n"), Some(4321));
        // Docker refuses an unterminated here-document; the lines stay read.
        assert_eq!(port("FROM a\nRUN cat <<EOF\nEXPOSE 4321\n"), Some(4321));
        // A delimiter is the whole word, quotes removed, as BuildKit reads it.
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nRUN <<END-OF-FILE\nEXPOSE 1234\nEND-OF-FILE\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nRUN <<'my eof' sh\nEXPOSE 1234\nmy eof\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nRUN <<E\"O\"F\nEXPOSE 1234\nEOF\n"),
            Some(4321)
        );
        // `<<-` strips leading tabs from the body and the delimiter line.
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nRUN <<-EOF\n\tEXPOSE 1234\n\t\tEOF\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nRUN <<EOF\nx\n\tEOF\nEXPOSE 1234\nEOF\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nCOPY <<EOF /etc/x\nEXPOSE 1234\nEOF\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nADD <<EOF /etc/x\nEXPOSE 1234\nEOF\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nEXPOSE 4321\nrun <<EOF\nEXPOSE 1234\nEOF\n"),
            Some(4321)
        );
        // Real here-documents are still skipped.
        assert_eq!(
            port("FROM a\nRUN 3<<EOF cat <&3\nEXPOSE 1234\nEOF\nEXPOSE 4321\n"),
            Some(4321)
        );
        assert_eq!(
            port("FROM a\nRUN <<\"EOT\" bash\nEXPOSE 1234\nEOT\nEXPOSE 4321\n"),
            Some(4321)
        );
    }

    #[test]
    fn many_unterminated_heredocs_are_read_in_linear_time() {
        // Each opener looks its delimiter up once in a map of line positions,
        // so the work grows with the file, not with openers times lines.
        let mut same = String::from("FROM a\n");
        let mut distinct = String::from("FROM a\n");
        for index in 0..8000 {
            same.push_str("RUN <<A\n");
            distinct.push_str(&format!("RUN <<A{index}\n"));
        }
        same.push_str("EXPOSE 4321\n");
        distinct.push_str("EXPOSE 4321\n");
        let started = std::time::Instant::now();
        assert_eq!(run(&[("Dockerfile", &same)], "app")[0].port, Some(4321));
        assert_eq!(run(&[("Dockerfile", &distinct)], "app")[0].port, Some(4321));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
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
