//! Skills of a project: instructions for certain work in `.agents/skills` or `.claude/skills`. An AI is only told
//! names and descriptions, and reads the rest itself when it needs it. Nothing of a skill runs on the server.
use anyhow::{Context, Result};
use futures_util::future::join_all;
use maisbot_protocol::Skill;

use crate::{
    Hub,
    db::Snapshot,
    files::{Files, Place},
};

const FOLDERS: [&str; 2] = [".agents/skills/", ".claude/skills/"];
const FILE: &str = "/SKILL.md";
/// Every skill takes room in each turn, and small models have little.
const MOST: usize = 40;
const ABOUT: usize = 300;
const LIMIT: usize = 256 * 1024;

fn is_skill(path: &str) -> bool {
    path.ends_with(FILE) && FOLDERS.iter().any(|folder| path.starts_with(folder)) && !path.contains(|c: char| c.is_control())
}

/// Name and description from the lines between `---` at the start. Only as much YAML as these files use.
fn head(text: &str) -> (Option<String>, Option<String>) {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().peekable();
    let (mut name, mut about) = (None, None);
    if lines.next().map(str::trim_end) != Some("---") {
        return (name, about);
    }
    while let Some(line) = lines.next().filter(|line| line.trim_end() != "---") {
        let Some((key, value)) = line.split_once(':').filter(|_| !line.starts_with([' ', '\t', '#'])) else { continue };
        let value = value.trim();
        let mut words = if value.starts_with(['|', '>']) { Vec::new() } else { vec![value] };
        while let Some(more) = lines.next_if(|line| line.is_empty() || line.starts_with([' ', '\t'])) {
            words.push(more.trim());
        }
        let value = words.join(" ");
        let quoted = |mark: char| value.strip_prefix(mark).and_then(|rest| rest.strip_suffix(mark));
        let value = match (quoted('"'), quoted('\'')) {
            (Some(inner), _) => inner.replace("\\\"", "\"").replace("\\n", " "),
            (_, Some(inner)) => inner.replace("''", "'"),
            _ => value.clone(),
        };
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match key.trim() {
            "name" => name = Some(value),
            "description" => about = Some(value),
            _ => {}
        }
    }
    (name.filter(|name| !name.is_empty()), about)
}

fn short(text: &str) -> String {
    match text.char_indices().nth(ABOUT) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.into(),
    }
}

impl Files {
    /// The skills among these files, each name once.
    pub async fn skills(&self, place: &Place, commit: &str) -> Result<Vec<Skill>> {
        let mut paths: Vec<_> = self.list(place, commit).await?.into_iter().filter(|path| is_skill(path)).collect();
        paths.truncate(MOST);
        let texts = join_all(paths.iter().map(|path| self.read(place, commit, path, LIMIT))).await;
        let mut found: Vec<Skill> = Vec::new();
        for (path, text) in paths.into_iter().zip(texts) {
            let Some(text) = text? else { continue };
            let (name, about) = head(&text);
            let folder = path.trim_end_matches(FILE).rsplit('/').next().unwrap_or_default();
            let skill = Skill { name: name.unwrap_or_else(|| folder.into()), about: about.unwrap_or_default(), path };
            if !found.iter().any(|other| other.name == skill.name) {
                found.push(skill);
            }
        }
        Ok(found)
    }
}

/// What an AI is told in every turn.
pub fn hint(skills: &[Skill]) -> Option<String> {
    let line = |skill: &Skill| format!("- {} ({}): {}", short(&skill.name), skill.path, short(&skill.about));
    let lines: Vec<_> = skills.iter().map(line).collect();
    (!lines.is_empty()).then(|| {
        format!(
            "This project has skills, which are instructions for certain work. If one fits your task or the user names it, also as \
             /name, read its file before you begin and follow it. Its own scripts and texts are beside that file; what you make belongs into the project as usual.\n{}",
            lines.join("\n")
        )
    })
}

impl Hub {
    /// The skills that the agent of the session has.
    pub async fn skills_of(&self, session: &str) -> Result<Vec<Skill>> {
        if self.db.is_planner(session)? {
            return self.project_skills(&self.db.project_of(session)?).await;
        }
        let Some(live) = self.db.live(session)? else { return Ok(Vec::new()) };
        self.files.skills(&self.place(session)?, &live.commit).await
    }

    /// The skills that a new session of the project starts with.
    pub async fn project_skills(&self, project: &str) -> Result<Vec<Skill>> {
        let Some((place, Snapshot { commit, .. })) = self.planned_files(project, None).await? else { return Ok(Vec::new()) };
        self.files.skills(&place, &commit).await
    }

    pub async fn read_skill(&self, project: &str, path: &str) -> Result<Option<String>> {
        let (place, files) = self.planned_files(project, None).await?.context("the project has no files yet")?;
        if is_skill(path) { self.files.read(&place, &files.commit, path, LIMIT).await } else { Ok(None) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_are_read_in_all_usual_forms() {
        let read = |text: &str| head(text);
        let some = |name: &str, about: &str| (Some(name.to_owned()), Some(about.to_owned()));
        assert_eq!(read("---\nname: test\ndescription: Runs: all tests\n---\n# x\nname: no"), some("test", "Runs: all tests"));
        assert_eq!(read("---\r\nname: \"a \\\"b\\\"\"\r\ndescription: 'it''s'\r\n---\r\n"), some("a \"b\"", "it's"));
        let folded = "---\nname: x\ndescription: >-\n  one\n  two\n\nmetadata:\n  name: wrong\nlicense: MIT\n---";
        assert_eq!(read(folded), some("x", "one two"));
        assert_eq!(read("# only text"), (None, None));
    }

    #[test]
    fn only_skills_are_skills() {
        assert!(is_skill(".agents/skills/a/SKILL.md") && is_skill(".claude/skills/b/c/SKILL.md"));
        for bad in ["skills/a/SKILL.md", ".agents/skills/a/README.md", ".agents/skills/a\n/SKILL.md", ".env"] {
            assert!(!is_skill(bad), "{bad}");
        }
        assert_eq!(hint(&[]), None);
        let long = Skill { name: "a".into(), about: "ä".repeat(1000), path: "p".into() };
        assert!(hint(&[long]).unwrap().chars().count() < 700);
    }
}
