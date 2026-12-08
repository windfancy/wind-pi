//! Skills and prompt templates discovered on disk.
//!
//! Layout of the on-disk resources:
//! - `<config>/skills/<name>/SKILL.md` or `<config>/skills/<name>.md`
//! - `<cwd>/.wind-pi/skills/...`
//! - `<config>/prompt-templates/<name>.md`
//! - `<cwd>/.wind-pi/prompt-templates/<name>.md`
//!
//! Project resources override user resources with the same name. Explicit
//! `--skill` / `--prompt-template` paths load first, so they win.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One loaded skill. Only its name and description enter the system prompt;
/// the body is injected when the user runs `/skill:<name>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
}

/// One prompt template; its file stem is the slash command.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptTemplate {
    pub name: String,
    pub body: String,
    pub path: PathBuf,
}

impl PromptTemplate {
    /// Substitutes `{cwd}`, `{args}`, and `{selection}` (empty when nothing is
    /// selected in the editor).
    pub fn expand(&self, cwd: &str, args: &str, selection: &str) -> String {
        self.body
            .replace("{cwd}", cwd)
            .replace("{args}", args)
            .replace("{selection}", selection)
    }
}

/// What to scan for.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    pub cwd: PathBuf,
    /// Agent directory (`~/.wind-pi`).
    pub config_dir: PathBuf,
    pub enable_skills: bool,
    pub enable_templates: bool,
    pub skill_paths: Vec<PathBuf>,
    pub template_paths: Vec<PathBuf>,
    /// Whether project resources (`.wind-pi/`) may be loaded.
    pub project: bool,
}

/// Skills and templates available to one run.
#[derive(Debug, Clone, Default)]
pub struct Resources {
    skills: BTreeMap<String, Skill>,
    templates: BTreeMap<String, PromptTemplate>,
}

impl LoadOptions {
    /// Options for one run: agent directory plus project resources, honoring
    /// the CLI switches that disable or add them.
    pub fn from_config(config: &wind_pi_base::config::Config, project: bool) -> Self {
        Self::from_config_at(config, &config.cwd.clone(), project)
    }

    /// Like `from_config`, with an explicit working directory (`/cd`).
    pub fn from_config_at(
        config: &wind_pi_base::config::Config,
        cwd: &Path,
        project: bool,
    ) -> Self {
        let config_dir = wind_pi_base::settings::Settings::default_path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            cwd: cwd.to_path_buf(),
            config_dir,
            enable_skills: !config.no_skills,
            enable_templates: !config.no_prompt_templates,
            skill_paths: config.skill_paths.clone(),
            template_paths: config.template_paths.clone(),
            project,
        }
    }
}

impl Resources {
    pub fn load(options: &LoadOptions) -> Self {
        let mut resources = Self::default();
        if options.enable_skills {
            for path in &options.skill_paths {
                resources.load_skill_path(path);
            }
            let mut dirs = vec![options.config_dir.join("skills")];
            if options.project {
                dirs.push(options.cwd.join(".wind-pi").join("skills"));
            }
            for dir in dirs {
                resources.load_skill_dir(&dir);
            }
        }
        if options.enable_templates {
            for path in &options.template_paths {
                resources.load_template_path(path);
            }
            let mut dirs = vec![options.config_dir.join("prompt-templates")];
            if options.project {
                dirs.push(options.cwd.join(".wind-pi").join("prompt-templates"));
            }
            for dir in dirs {
                resources.load_template_dir(&dir);
            }
        }
        resources
    }

    pub fn skills(&self) -> impl Iterator<Item = &Skill> {
        self.skills.values()
    }

    pub fn templates(&self) -> impl Iterator<Item = &PromptTemplate> {
        self.templates.values()
    }

    pub fn skill(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    pub fn template(&self, name: &str) -> Option<&PromptTemplate> {
        self.templates.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.templates.is_empty()
    }

    /// Skill names as `/skill:<name>`, plus templates as `/<name>`.
    pub fn command_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .skills
            .keys()
            .map(|name| format!("/skill:{name}"))
            .collect();
        names.extend(self.templates.keys().map(|name| format!("/{name}")));
        names
    }

    /// The system-prompt section listing available skills, if any.
    pub fn prompt_section(&self) -> Option<String> {
        if self.skills.is_empty() {
            return None;
        }
        let mut text = String::from("<skills>\n");
        text.push_str(
            "Load a skill with /skill:<name> when its description matches the task.\n",
        );
        for skill in self.skills.values() {
            text.push_str(&format!(
                "- {}: {}\n",
                skill.name,
                skill.description.trim()
            ));
        }
        text.push_str("</skills>");
        Some(text)
    }

    /// The system-prompt section, recalling the skills that match `query`.
    ///
    /// Up to [`RECALL_LIMIT`] matching skills carry their full body; the rest
    /// stay one line each. Without a query (a session restored before any
    /// task), or when nothing matches, the section lists names only, as
    /// before: a wrong recall costs prompt tokens without helping.
    pub fn prompt_section_recalled(&self, query: Option<&str>) -> Option<String> {
        if self.skills.is_empty() {
            return None;
        }
        let query = query.map(str::trim).filter(|query| !query.is_empty());
        let Some(query) = query else {
            return self.prompt_section();
        };
        let query_words = keywords(query);
        if query_words.is_empty() {
            return self.prompt_section();
        }
        let mut scored: Vec<(&Skill, usize)> = self
            .skills
            .values()
            .filter_map(|skill| {
                let text = format!("{} {}", skill.name, skill.description);
                let score = query_words.intersection(&keywords(&text)).count();
                (score > 0).then_some((skill, score))
            })
            .collect();
        if scored.is_empty() {
            return self.prompt_section();
        }
        scored.sort_by(|(a, score_a), (b, score_b)| {
            score_b.cmp(score_a).then_with(|| a.name.cmp(&b.name))
        });
        let recalled: Vec<&Skill> = scored
            .iter()
            .take(RECALL_LIMIT)
            .map(|(skill, _)| *skill)
            .collect();

        let mut text = String::from("<skills>\n");
        text.push_str(
            "Load a skill with /skill:<name> when its description matches the task.\n",
        );
        text.push_str("Recalled for this task (full text):\n");
        for skill in &recalled {
            text.push_str(&format!("<skill name=\"{}\">\n", skill.name));
            text.push_str(skill.body.trim());
            text.push_str("\n</skill>\n");
        }
        let others: Vec<&Skill> = self
            .skills
            .values()
            .filter(|skill| !recalled.iter().any(|recalled| recalled.name == skill.name))
            .collect();
        if !others.is_empty() {
            text.push_str("Other skills:\n");
            for skill in others {
                text.push_str(&format!(
                    "- {}: {}\n",
                    skill.name,
                    skill.description.trim()
                ));
            }
        }
        text.push_str("</skills>");
        Some(text)
    }

    fn load_skill_path(&mut self, path: &Path) {
        if path.is_dir() {
            self.load_skill_dir(path);
        } else if let Some(skill) = read_skill(path) {
            self.skills.insert(skill.name.clone(), skill);
        }
    }

    fn load_skill_dir(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let skill = if path.is_dir() {
                read_skill(&path.join("SKILL.md"))
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                read_skill(&path)
            } else {
                None
            };
            if let Some(skill) = skill {
                self.skills.insert(skill.name.clone(), skill);
            }
        }
    }

    fn load_template_path(&mut self, path: &Path) {
        if path.is_dir() {
            self.load_template_dir(path);
        } else if let Some(template) = read_template(path) {
            self.templates.insert(template.name.clone(), template);
        }
    }

    fn load_template_dir(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.extension().and_then(|ext| ext.to_str()) == Some("md")
                && let Some(template) = read_template(&path)
            {
                self.templates.insert(template.name.clone(), template);
            }
        }
    }
}

/// Reads a skill file: optional `---` frontmatter with `name`/`description`,
/// then the body. The directory or file stem names a skill without frontmatter.
fn read_skill(path: &Path) -> Option<Skill> {
    let text = std::fs::read_to_string(path).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let stem = skill_name_from_path(path);
    let (front, body) = split_frontmatter(&text);
    let name = front
        .get("name")
        .cloned()
        .unwrap_or(stem);
    let description = front
        .get("description")
        .cloned()
        .unwrap_or_default();
    Some(Skill {
        name,
        description,
        body: body.to_string(),
        path: path.to_path_buf(),
    })
}

fn skill_name_from_path(path: &Path) -> String {
    if path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
        return path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("skill")
            .to_string();
    }
    path.file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("skill")
        .to_string()
}

fn read_template(path: &Path) -> Option<PromptTemplate> {
    let body = std::fs::read_to_string(path).ok()?;
    let name = path.file_stem()?.to_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    Some(PromptTemplate {
        name,
        body,
        path: path.to_path_buf(),
    })
}

/// Splits `---` frontmatter into key/value pairs; returns the rest as the body.
fn split_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let mut front = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---") else {
        return (front, text);
    };
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'));
    let Some(rest) = rest else {
        return (front, text);
    };
    let Some(end) = rest.find("\n---") else {
        return (front, text);
    };
    let header = &rest[..end];
    for line in header.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        front.insert(key.trim().to_string(), value.trim().to_string());
    }
    let after = &rest[end + 4..];
    let body = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n')).unwrap_or(after);
    (front, body)
}

/// How many matching skills a recall carries in full.
const RECALL_LIMIT: usize = 3;

/// English words that say nothing about a task. Without this list a query
/// containing "the" or "with" matches every skill that also contains it.
const STOP_WORDS: &[&str] = &[
    "about", "after", "also", "and", "any", "are", "been", "before", "but", "can",
    "could", "each", "for", "from", "get", "had", "has", "have", "here", "how", "into",
    "its", "just", "make", "more", "most", "need", "not", "only", "other", "our", "over",
    "should", "some", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "very", "was", "were", "what", "when", "where",
    "which", "while", "who", "why", "will", "with", "would", "you", "your",
];

/// Match keys for a recall query and for a skill's name and description:
/// ASCII words of three or more characters (stop words dropped), and CJK
/// two-character windows (one character when a run is that short).
fn keywords(text: &str) -> std::collections::BTreeSet<String> {
    fn flush_ascii(out: &mut std::collections::BTreeSet<String>, word: &mut String) {
        if word.chars().count() >= 3 && !STOP_WORDS.contains(&word.as_str()) {
            out.insert(std::mem::take(word));
        } else {
            word.clear();
        }
    }
    fn flush_cjk(out: &mut std::collections::BTreeSet<String>, run: &mut Vec<char>) {
        match run.len() {
            0 => {}
            1 => {
                out.insert(run[0].to_string());
            }
            _ => {
                for pair in run.windows(2) {
                    out.insert(pair.iter().collect());
                }
            }
        }
        run.clear();
    }

    let mut out = std::collections::BTreeSet::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();
    for ch in text.to_lowercase().chars() {
        let is_cjk = matches!(ch as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF);
        if is_cjk {
            flush_ascii(&mut out, &mut ascii);
            cjk.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut out, &mut cjk);
            ascii.push(ch);
        } else {
            flush_ascii(&mut out, &mut ascii);
            flush_cjk(&mut out, &mut cjk);
        }
    }
    flush_ascii(&mut out, &mut ascii);
    flush_cjk(&mut out, &mut cjk);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        crate::test_support::temp_dir(name)
    }

    #[test]
    fn loads_skills_from_directories_and_files() {
        let root = temp("resources-skills");
        let config = root.join("config");
        let cwd = root.join("project");
        std::fs::create_dir_all(config.join("skills/browser")).unwrap();
        std::fs::create_dir_all(cwd.join(".wind-pi/skills")).unwrap();
        std::fs::write(
            config.join("skills/browser/SKILL.md"),
            "---\nname: browser\ndescription: Drive a browser\n---\nUse the tool.",
        )
        .unwrap();
        std::fs::write(
            cwd.join(".wind-pi/skills/review.md"),
            "Review the diff carefully.",
        )
        .unwrap();

        let resources = Resources::load(&LoadOptions {
            cwd: cwd.clone(),
            config_dir: config,
            enable_skills: true,
            enable_templates: true,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        let names: Vec<&str> = resources.skills().map(|skill| skill.name.as_str()).collect();
        assert_eq!(names, vec!["browser", "review"]);
        assert_eq!(resources.skill("browser").unwrap().body, "Use the tool.");
        assert_eq!(resources.skill("browser").unwrap().description, "Drive a browser");
        assert_eq!(resources.skill("review").unwrap().body, "Review the diff carefully.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_resources_override_user_resources() {
        let root = temp("resources-override");
        let config = root.join("config/skills/dup");
        let project = root.join("project/.wind-pi/skills/dup");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(config.join("SKILL.md"), "user").unwrap();
        std::fs::write(project.join("SKILL.md"), "project").unwrap();
        let resources = Resources::load(&LoadOptions {
            cwd: root.join("project"),
            config_dir: root.join("config"),
            enable_skills: true,
            enable_templates: false,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        assert_eq!(resources.skill("dup").unwrap().body, "project");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_templates_and_expands_variables() {
        let root = temp("resources-templates");
        let config = root.join("config");
        std::fs::create_dir_all(config.join("prompt-templates")).unwrap();
        std::fs::write(
            config.join("prompt-templates/review.md"),
            "Review {args} in {cwd}{selection}",
        )
        .unwrap();
        let resources = Resources::load(&LoadOptions {
            cwd: root.join("work"),
            config_dir: config,
            enable_skills: false,
            enable_templates: true,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        let template = resources.template("review").unwrap();
        assert_eq!(
            template.expand("/root/work", "src", ""),
            "Review src in /root/work"
        );
        assert_eq!(
            resources.command_names(),
            vec!["/review".to_string()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prompt_section_lists_skills_only() {
        let root = temp("resources-prompt");
        let config = root.join("config");
        std::fs::create_dir_all(config.join("skills/one")).unwrap();
        std::fs::write(
            config.join("skills/one/SKILL.md"),
            "---\ndescription: first\n---\nbody",
        )
        .unwrap();
        let resources = Resources::load(&LoadOptions {
            cwd: root.join("work"),
            config_dir: config,
            enable_skills: true,
            enable_templates: false,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        let section = resources.prompt_section().unwrap();
        assert!(section.contains("- one: first"));
        assert!(section.contains("/skill:<name>"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn recall_resources(root: &Path) -> Resources {
        let config = root.join("config");
        for (name, description, body) in [
            ("browser", "Drive a browser", "OPEN THE PAGE"),
            ("review", "Review the diff", "READ THE PATCH"),
            ("deploy", "Ship the release", "TAG THE COMMIT"),
        ] {
            let dir = config.join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\ndescription: {description}\n---\n{body}"),
            )
            .unwrap();
        }
        Resources::load(&LoadOptions {
            cwd: root.join("work"),
            config_dir: config,
            enable_skills: true,
            enable_templates: false,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        })
    }

    #[test]
    fn recall_injects_the_matching_skill_in_full_and_lists_the_rest() {
        let root = temp("resources-recall");
        let resources = recall_resources(&root);
        let section = resources
            .prompt_section_recalled(Some("please review the diff of my change"))
            .unwrap();
        assert!(section.contains("<skill name=\"review\">"), "{section}");
        assert!(section.contains("READ THE PATCH"), "{section}");
        assert!(!section.contains("OPEN THE PAGE"));
        assert!(section.contains("- browser: Drive a browser"), "{section}");
        assert!(section.contains("- deploy: Ship the release"), "{section}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recall_without_a_query_lists_names_only() {
        let root = temp("resources-recall-none");
        let resources = recall_resources(&root);
        let section = resources.prompt_section_recalled(None).unwrap();
        assert!(!section.contains("<skill name="), "{section}");
        assert!(section.contains("- review: Review the diff"), "{section}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recall_falls_back_when_nothing_matches() {
        let root = temp("resources-recall-miss");
        let resources = recall_resources(&root);
        let section = resources
            .prompt_section_recalled(Some("unrelated zzqx"))
            .unwrap();
        assert!(!section.contains("<skill name="), "{section}");
        assert!(section.contains("- review: Review the diff"), "{section}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recall_caps_the_full_texts_at_three() {
        let root = temp("resources-recall-cap");
        let config = root.join("config");
        for index in 0..5 {
            let dir = config.join("skills").join(format!("skill{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\ndescription: deploy the release\n---\nbody {index}"),
            )
            .unwrap();
        }
        let resources = Resources::load(&LoadOptions {
            cwd: root.join("work"),
            config_dir: config,
            enable_skills: true,
            enable_templates: false,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        let section = resources
            .prompt_section_recalled(Some("deploy the release"))
            .unwrap();
        assert_eq!(section.matches("<skill name=").count(), RECALL_LIMIT);
        assert_eq!(section.matches("- skill").count(), 2, "{section}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keywords_cover_ascii_and_chinese() {
        let words = keywords("Review 一下 edit.rs");
        assert!(words.contains("review"));
        assert!(words.contains("edit"));
        assert!(words.contains("一下"));
        assert!(!words.contains("rs"));
    }
}
