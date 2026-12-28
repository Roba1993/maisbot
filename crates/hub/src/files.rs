//! Records the state of a session's files. The files and all their states stay in the VM; the hub only
//! keeps the number and the commit id of each state and asks the VM when somebody wants to look.
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use robos_protocol::ExecSpec;

use crate::runner_link::Link;

/// Ends with code 3 if there are no files. `$1`: number of the new state, `$2`: commit of the last one.
/// Uses its own index, so what the agent has staged stays as it is.
const RECORD: &str = r#"set -e
[ -e .git ] || { [ -n "$(ls -A)" ] || exit 3; git init -q; }
head=$(git rev-parse -q --verify 'HEAD^{commit}' || true)
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
cp "$(git rev-parse --git-path index)" "$work/index" 2>/dev/null || true
export GIT_INDEX_FILE="$work/index"
git add -A --ignore-errors >&2 || true
tree=$(git write-tree)
last=
if [ -n "$2" ] && git cat-file -e "$2^{commit}" 2>/dev/null; then last=$2; fi
if [ -n "$last" ] && [ "$(git rev-parse "$last^{tree}")" = "$tree" ]; then
  echo "commit $last"
  exit 0
fi
export GIT_AUTHOR_NAME=robos GIT_AUTHOR_EMAIL=agent@robos.invalid GIT_COMMITTER_NAME=robos GIT_COMMITTER_EMAIL=agent@robos.invalid
commit=$(git commit-tree ${head:+-p "$head"} ${last:+-p "$last"} -m 'robos state' "$tree")
git update-ref "refs/robos/$1" "$commit"
sync
echo "commit $commit"
if [ -n "$last" ]; then git diff-tree -r --name-only -z "$last" "$commit"; else git ls-tree -r --name-only -z "$commit"; fi |
  tr -dc '\000' | wc -c | sed 's/^ */files /'
# Repositories inside the project are not part of it for Git.
{ git ls-files -s | sed -n 's/^160000 [^\t]*\t//p'; git ls-files -o --exclude-standard --directory; } | head -n 20 | sed 's/^/skipped /'"#;

/// A recorded state of the files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Recorded {
    pub commit: String,
    pub files: usize,
    /// Paths that Git could not take in.
    pub skipped: Vec<String>,
}

fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Reads the answer of `RECORD`. It comes from the VM, so only expected values pass.
fn parse(text: &str) -> Result<Recorded> {
    let mut recorded = Recorded::default();
    for line in text.lines() {
        match line.split_once(' ').context("unexpected answer from the VM")? {
            ("commit", id) if is_id(id) => recorded.commit = id.into(),
            ("files", count) => recorded.files = count.parse().context("unexpected answer from the VM")?,
            ("skipped", path) => recorded.skipped.push(path.into()),
            _ => bail!("unexpected answer from the VM"),
        }
    }
    if recorded.commit.is_empty() {
        bail!("the VM named no commit");
    }
    Ok(recorded)
}

/// Records the current files as state `number`. Without files there is nothing to record; without
/// changes the answer holds the commit `last` again.
pub async fn record(link: &Arc<Link>, session: &str, number: i64, last: &str) -> Result<Option<Recorded>> {
    let spec = ExecSpec::sh(RECORD, [number.to_string().as_str(), last]);
    let answer = link.open(session, spec).await?.collect(&[][..], 1024 * 1024).await?;
    match answer.code {
        0 => parse(&String::from_utf8_lossy(&answer.stdout)).map(Some),
        3 => Ok(None),
        _ => bail!("{}", String::from_utf8_lossy(&answer.stderr).trim()),
    }
}

/// Changes between two states as a patch.
pub async fn diff(link: &Arc<Link>, session: &str, from: &str, to: &str, limit: usize) -> Result<Vec<u8>> {
    let spec = ExecSpec::new(["git", "diff", "--no-color", "--no-ext-diff", from, to]);
    let answer = link.open(session, spec).await?.collect(&[][..], limit).await?;
    if answer.code != 0 {
        bail!("{}", String::from_utf8_lossy(&answer.stderr).trim());
    }
    Ok(answer.stdout.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_of_the_vm_are_checked() {
        let id = "a".repeat(40);
        let good = parse(&format!("commit {id}\nfiles 3\nskipped a b/\n")).unwrap();
        assert_eq!(good, Recorded { commit: id.clone(), files: 3, skipped: vec!["a b/".into()] });
        for bad in ["".into(), "commit --output=x\n".into(), format!("commit {id}\nfiles x\n"), format!("commit {id}\nother 1\n")]
        {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
