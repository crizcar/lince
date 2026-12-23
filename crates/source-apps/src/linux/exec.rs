//! The `Exec` key: quoting and field codes.

/// Split into words as a shell would, without any expansion: double quotes
/// (with `\` before `"`, `` ` ``, `$` and `\`), and also single quotes and a
/// bare `\`, which are not in the specification but are found in practice.
/// `None` if a quote is not closed.
pub(crate) fn split(exec: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => out.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '`' | '$' | '\\') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().extend(chars.next()),
            c => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    Some(out)
}

/// The command to run for `exec`, started without files. `None` if it is
/// malformed or empty.
pub(crate) fn command(exec: &str, name: &str, icon: &str, file: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for word in split(exec)? {
        if word == "%i" {
            if !icon.is_empty() {
                out.extend(["--icon".to_string(), icon.to_string()]);
            }
            continue;
        }
        let mut done = String::with_capacity(word.len());
        let mut dropped = false;
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                done.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => done.push('%'),
                Some('c') => done.push_str(name),
                Some('k') => done.push_str(file),
                // Files and URLs (there are none) and obsolete codes.
                _ => dropped = true,
            }
        }
        if !(dropped && done.is_empty()) {
            out.push(done);
        }
    }
    (!out.first()?.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(exec: &str) -> Vec<String> {
        command(exec, "My App", "my-icon", "/a/b.desktop").unwrap()
    }

    #[test]
    fn quoting() {
        assert_eq!(run("app  -a\tb"), ["app", "-a", "b"]);
        assert_eq!(
            run(r#""/opt/My App/run" --x="a b" "" 'c d'"#),
            ["/opt/My App/run", "--x=a b", "", "c d"]
        );
        assert_eq!(run(r#"a "\"\`\$\\ \n""#), ["a", r#""`$\ \n"#]);
        // As Wine writes it, after the string escapes are undone.
        assert_eq!(
            run(r#"env WINEPREFIX="/h/.wine" wine C:\\Program\ Files\\x.exe"#),
            [
                "env",
                "WINEPREFIX=/h/.wine",
                "wine",
                r"C:\Program Files\x.exe"
            ]
        );
        assert_eq!(split("a \"b"), None);
        assert_eq!(split("a 'b"), None);
    }

    #[test]
    fn field_codes() {
        assert_eq!(run("app %U"), ["app"]);
        assert_eq!(run("app %f --new"), ["app", "--new"]);
        assert_eq!(run("app --file=%f"), ["app", "--file="]);
        assert_eq!(run("app %i"), ["app", "--icon", "my-icon"]);
        // Not split again: a name cannot add words.
        assert_eq!(run("app -t %c %k"), ["app", "-t", "My App", "/a/b.desktop"]);
        assert_eq!(run("app 100%% %d %m"), ["app", "100%"]);
        assert_eq!(command("app %i", "n", "", "f").unwrap(), ["app"]);
        assert_eq!(command("%U", "n", "", "f"), None);
        assert_eq!(command("", "n", "", "f"), None);
    }
}
