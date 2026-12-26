//! The rule on a file of `NAME=value` lines (`.env`): the lines that set a name EVY owns become
//! EVY's, and every other line stays as it is.

/// `mine` with the lines of `evys`, and with no other line that sets a name of `owned`.
pub(super) fn apply(mine: &str, evys: &str, owned: &[String]) -> String {
    let mut left: Vec<&str> = evys.lines().collect();
    let mut text = String::with_capacity(mine.len() + evys.len());
    for line in mine.split_inclusive('\n') {
        let name = name_set(line);
        if !owned.iter().any(|owned| name == Some(owned)) {
            text.push_str(line);
        } else if let Some(at) = left.iter().position(|evys| name_set(evys) == name) {
            push_line(&mut text, left.remove(at));
        }
    }
    for line in left {
        push_line(&mut text, line);
    }
    text
}

/// The name a line sets, in the forms Hermes reads: `NAME=`, `export NAME=` and `'NAME'=`.
fn name_set(line: &str) -> Option<&str> {
    let (name, _) = line.split_once('=')?;
    let name = name.trim();
    let exported = (name.strip_prefix("export")).filter(|rest| rest.starts_with([' ', '\t']));
    Some(exported.unwrap_or(name).trim_start().trim_matches('\''))
}

fn push_line(text: &mut String, line: &str) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
}
