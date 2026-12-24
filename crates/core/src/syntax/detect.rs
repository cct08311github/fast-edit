//! Which language a file is in, from its name and its first lines.
use super::{lex, Class, Lang, State};

/// Lines looked at.
const HEAD: usize = 200;

fn by_extension(ext: &str) -> Option<Lang> {
    Some(match ext {
        "txt" | "text" => Lang::Plain,
        "pls" | "plsql" | "pks" | "pkb" | "pkg" | "prc" | "fnc" | "trg" | "tps" | "tpb" | "vw" => Lang::PlSql,
        "tsql" => Lang::TSql,
        "cs" | "csx" => Lang::CSharp,
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "inl" => Lang::Cpp,
        "java" => Lang::Java,
        "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
        "ts" | "mts" | "cts" | "tsx" => Lang::TypeScript,
        "py" | "pyw" | "pyi" => Lang::Python,
        "ps1" | "psm1" | "psd1" => Lang::PowerShell,
        "bat" | "cmd" => Lang::Batch,
        "sh" | "bash" | "zsh" | "ksh" => Lang::Shell,
        "json" | "jsonc" | "json5" => Lang::Json,
        "xml" | "xsd" | "xsl" | "xslt" | "svg" | "xaml" | "config" | "csproj" | "vcxproj" | "props" | "targets"
        | "resx" | "wsdl" | "plist" => Lang::Xml,
        "html" | "htm" | "xhtml" => Lang::Html,
        "css" => Lang::Css,
        "yaml" | "yml" => Lang::Yaml,
        "ini" | "properties" | "cfg" | "conf" | "inf" | "toml" | "editorconfig" => Lang::Ini,
        "md" | "markdown" => Lang::Markdown,
        "rs" => Lang::Rust,
        "go" => Lang::Go,
        "log" => Lang::Log,
        _ => return None,
    })
}

fn by_name(name: &str) -> Option<Lang> {
    Some(match name {
        ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile" | ".zshrc" | ".zprofile" | ".zshenv" => Lang::Shell,
        ".gitconfig" | ".npmrc" | "cargo.lock" => Lang::Ini,
        _ => return None,
    })
}

/// `#!/usr/bin/env python3` and the like.
fn by_shebang(line: &str) -> Option<Lang> {
    let mut words = line.strip_prefix("#!")?.split_ascii_whitespace();
    let mut program = words.next()?.rsplit('/').next()?;
    if program == "env" {
        program = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    Some(match program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
        "sh" | "bash" | "zsh" | "ksh" | "dash" | "ash" => Lang::Shell,
        "python" => Lang::Python,
        "node" | "nodejs" => Lang::JavaScript,
        "pwsh" | "powershell" => Lang::PowerShell,
        _ => return None,
    })
}

fn by_markup(head: &str) -> Option<Lang> {
    let start = head.trim_start_matches(['\u{FEFF}', ' ', '\t', '\r', '\n']);
    let lower: String = start.chars().take(64).collect::<String>().to_ascii_lowercase();
    if lower.starts_with("<?xml") {
        Some(Lang::Xml)
    } else if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        Some(Lang::Html)
    } else {
        None
    }
}

/// The head in lower case, with comments and strings blanked out.
fn sql_code(head: &str) -> Vec<String> {
    let mut state = State::default();
    let mut spans = vec![];
    head.lines()
        .take(HEAD)
        .map(|line| {
            let mut units: Vec<u16> = line.encode_utf16().collect();
            state = lex(Lang::Sql, state, &units, &[], true, Some(&mut spans));
            for s in &spans {
                if matches!(s.class, Class::Comment | Class::DocComment | Class::String | Class::Escape) {
                    units[s.start as usize..s.end as usize].fill(b' ' as u16);
                }
            }
            String::from_utf16_lossy(&units).to_ascii_lowercase()
        })
        .collect()
}

/// PL/SQL or T-SQL, if only one of the two shows.
fn dialect(head: &str) -> Option<Lang> {
    const ORACLE: [&str; 9] = [
        "varchar2",
        "%type",
        "%rowtype",
        "dbms_",
        "create or replace package",
        "pls_integer",
        "sys_refcursor",
        "raise_application_error",
        ":new.",
    ];
    const MICROSOFT: [&str; 8] =
        ["set nocount ", "set ansi_nulls ", "set quoted_identifier ", "[dbo].", "nvarchar(max)", "declare @", "@@", "@@rowcount"];
    let lines = sql_code(head);
    let has = |marks: &[&str]| lines.iter().any(|l| marks.iter().any(|m| l.contains(m)));
    let oracle = has(&ORACLE);
    let microsoft = has(&MICROSOFT) || lines.iter().any(|l| l.trim() == "go");
    match (oracle, microsoft) {
        (true, false) => Some(Lang::PlSql),
        (false, true) => Some(Lang::TSql),
        _ => None,
    }
}

/// `name` is the file name, with or without its folders; `head` the start of the text.
/// A `.sql` file whose dialect does not show is plain SQL.
pub fn detect(name: &str, head: &str) -> Lang {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    if let Some(lang) = by_name(&name) {
        return lang;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e);
    if ext == Some("sql") {
        return dialect(head).unwrap_or(Lang::Sql);
    }
    if let Some(lang) = ext.and_then(by_extension) {
        return lang;
    }
    let first = head.trim_start_matches('\u{FEFF}').lines().next().unwrap_or("");
    let found = by_shebang(first).or_else(|| by_markup(head));
    // Without any extension the content may still tell an SQL script.
    found.or_else(|| ext.is_none().then(|| dialect(head)).flatten()).unwrap_or(Lang::Plain)
}
