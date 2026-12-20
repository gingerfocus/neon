//! Finds the mistakes in what a TeX program prints.

/// How many problems are told. One mistake often causes many.
const MOST: usize = 5;

/// What is wrong with the document called `main`, one problem to a line.
pub fn problems(output: &str, main: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut found: Vec<String> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some((file, number, message)) = placed(line) else {
            // A missing file has no line in this form.
            if let Some(message) = line.strip_prefix("! LaTeX Error: ")
                && !found.iter().any(|known| known == message)
            {
                found.push(message.to_owned());
            }
            continue;
        };
        // These follow what went wrong.
        if message.starts_with("==> Fatal error")
            || (message.starts_with("Emergency stop") && !found.is_empty())
        {
            continue;
        }
        let mut text = if file == main {
            format!("Line {number}: {message}")
        } else {
            format!("{file}, line {number}: {message}")
        };
        // TeX does not name the command, but shows the line up to it.
        if message.starts_with("Undefined control sequence") {
            let mark = format!("l.{number} ");
            let command = lines[at..]
                .iter()
                .find_map(|line| line.strip_prefix(&mark)?.rfind('\\').map(|i| (line, i)))
                .map(|(line, i)| line[mark.len() + i..].trim());
            if let Some(command) = command {
                text = format!("{} {command}", text.trim_end_matches('.'));
            }
        }
        if !found.contains(&text) {
            found.push(text);
        }
    }
    if found.is_empty() {
        let told = |line: &&&str| line.starts_with("! ") || line.starts_with("error: ");
        found.extend(lines.iter().filter(told).map(ToString::to_string));
    }
    if found.is_empty() {
        let last = lines.iter().rev().filter(|line| !line.trim().is_empty());
        found.extend(last.take(MOST).map(ToString::to_string));
        found.reverse();
    }
    found.truncate(MOST);
    found.join("\n")
}

/// Splits `./file.tex:12: message`, which Tectonic starts with `error: `.
fn placed(line: &str) -> Option<(&str, usize, &str)> {
    let line = line.strip_prefix("error: ").unwrap_or(line);
    let line = line.strip_prefix("./").unwrap_or(line);
    let (file, rest) = line.split_once(':')?;
    let (number, message) = rest.split_once(':')?;
    let message = message.trim().trim_start_matches("! ");
    let is_file = file
        .rsplit_once('.')
        .is_some_and(|(_, end)| !end.contains(' '));
    (is_file && !message.is_empty()).then_some((file, number.parse().ok()?, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistakes_are_told_with_their_place() {
        let latexmk = "This is pdfTeX\n(./Doc.tex\n./Doc.tex:5: Undefined control sequence.\n\
                       l.5 Some \\nope\n               here\n\
                       ./parts/one.tex:3: LaTeX Error: File `x.sty' not found.\n\
                       ./Doc.tex:5: Undefined control sequence.\nl.5 Some \\nope\n";
        assert_eq!(
            problems(latexmk, "Doc.tex"),
            "Line 5: Undefined control sequence \\nope\n\
             parts/one.tex, line 3: LaTeX Error: File `x.sty' not found."
        );
        let missing = "! LaTeX Error: File `x.sty' not found.\n\n./Doc.tex:1: Emergency stop.\n\
                       ./Doc.tex:1:  ==> Fatal error occurred, no output PDF file produced!\n";
        assert_eq!(problems(missing, "Doc.tex"), "File `x.sty' not found.");
        let tectonic = "note: Running TeX ...\nerror: Doc.tex:2: ! LaTeX Error: Bad\n\
                        error: something bad happened inside XeTeX; its output follows:\n";
        assert_eq!(problems(tectonic, "Doc.tex"), "Line 2: LaTeX Error: Bad");
    }

    #[test]
    fn a_failure_without_a_place_is_told_too() {
        let said = "note: 12:30: start\nerror: could not fetch the bundle\n";
        assert_eq!(problems(said, "D.tex"), "error: could not fetch the bundle");
        assert_eq!(problems("one\n\ntwo\n", "D.tex"), "one\ntwo");
    }
}
