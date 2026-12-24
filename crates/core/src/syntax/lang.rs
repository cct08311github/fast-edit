//! One definition per language. Colouring, bracket matching and the editing
//! features to come (comment toggling, indentation) all read this table.
use super::state::Str;
use super::state::*;
use super::words::*;
use super::Class;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

/// FNV-1a: the words are few, short and fixed, and are looked up very often.
struct Fnv(u64);
impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xCBF2_9CE4_8422_2325)
    }
}
impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = bytes.iter().fold(self.0, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3));
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lang {
    #[default]
    Plain,
    PlSql,
    TSql,
    Sql,
    CSharp,
    /// C and C++.
    Cpp,
    Java,
    JavaScript,
    TypeScript,
    Python,
    PowerShell,
    Batch,
    Shell,
    Json,
    Xml,
    Html,
    Css,
    Yaml,
    /// INI and `.properties`.
    Ini,
    Markdown,
    Rust,
    Go,
    Log,
}

/// What editing commands need to know about a language.
#[derive(Debug)]
pub struct Syntax {
    pub name: &'static str,
    pub line_comment: Option<&'static str>,
    pub block_comment: Option<(&'static str, &'static str)>,
    /// A line ending with one of these indents the next one.
    pub indent_after: &'static [&'static str],
    /// A line starting with one of these moves back.
    pub outdent: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Plain,
    Code,
    Markup { html: bool },
    Batch,
    Yaml,
    Ini,
    Markdown,
    Log,
}

/// Special rules of the code scanner.
pub(super) const PREPROCESSOR: u32 = 1;
pub(super) const PLSQL: u32 = 2;
pub(super) const TSQL: u32 = 4;
/// `:name` bind variables.
pub(super) const BIND: u32 = 8;
pub(super) const REGEX: u32 = 16;
pub(super) const PYTHON: u32 = 32;
/// `@Name` is a decorator or annotation.
pub(super) const AT_NAME: u32 = 64;
pub(super) const POWERSHELL: u32 = 128;
pub(super) const SHELL: u32 = 256;
pub(super) const RUST: u32 = 512;
pub(super) const CPP: u32 = 1024;
pub(super) const CSS: u32 = 2048;
pub(super) const JSON: u32 = 4096;
/// Words are looked up without regard to case.
pub(super) const FOLD: u32 = 8192;

pub(super) struct Def {
    pub syntax: Syntax,
    pub kind: Kind,
    pub features: u32,
    pub line: &'static [&'static str],
    pub doc_line: &'static [&'static str],
    pub block: Option<(&'static str, &'static str)>,
    pub doc_block: &'static [&'static str],
    pub nested: bool,
    /// Openers, longest first where one is the start of another.
    pub strings: &'static [(&'static str, Str)],
    /// Punctuation that a word may start with, and may continue with.
    pub word_start: &'static str,
    pub word_part: &'static str,
    /// Keywords, types and built-in functions, separated by blanks.
    pub words: [&'static str; 3],
}

impl Def {
    pub fn has(&self, f: u32) -> bool {
        self.features & f != 0
    }
}

const NONE: Def = Def {
    syntax: Syntax { name: "", line_comment: None, block_comment: None, indent_after: &[], outdent: &[] },
    kind: Kind::Code,
    features: 0,
    line: &[],
    doc_line: &[],
    block: None,
    doc_block: &[],
    nested: false,
    strings: &[],
    word_start: "",
    word_part: "",
    words: ["", "", ""],
};

const fn syntax(
    name: &'static str,
    line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    indent_after: &'static [&'static str],
    outdent: &'static [&'static str],
) -> Syntax {
    Syntax { name, line_comment, block_comment, indent_after, outdent }
}

const C_BLOCK: (&str, &str) = ("/*", "*/");
const XML_BLOCK: (&str, &str) = ("<!--", "-->");
const BRACES_IN: &[&str] = &["{", "(", "["];
const BRACES_OUT: &[&str] = &["}", ")", "]"];
const SQL_IN: &[&str] = &["(", "begin", "then", "else", "loop", "is", "as", "declare"];
const SQL_OUT: &[&str] = &[")", "end", "else", "elsif", "exception"];

/// `'...'` and `"..."` on one line with backslash escapes.
const ESCAPED: &[(&str, Str)] =
    &[("\"", Str::new(b'"', BACKSLASH)), ("'", Str::new(b'\'', BACKSLASH))];
const SQL_STRINGS: &[(&str, Str)] = &[
    ("n'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("N'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("\"", Str::name(b'"', DOUBLED)),
    ("`", Str::name(b'`', DOUBLED)),
];
const TSQL_STRINGS: &[(&str, Str)] = &[
    ("n'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("N'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("'", Str::new(b'\'', DOUBLED | MULTILINE)),
    ("\"", Str::name(b'"', DOUBLED)),
    ("[", Str::name(b']', DOUBLED)),
];
const CSHARP_STRINGS: &[(&str, Str)] = &[
    ("$\"\"\"", Str::triple(b'"', MULTILINE | BRACE)),
    ("\"\"\"", Str::triple(b'"', MULTILINE)),
    ("$@\"", Str::new(b'"', DOUBLED | MULTILINE | BRACE)),
    ("@$\"", Str::new(b'"', DOUBLED | MULTILINE | BRACE)),
    ("@\"", Str::new(b'"', DOUBLED | MULTILINE)),
    ("$\"", Str::new(b'"', BACKSLASH | BRACE)),
    ("\"", Str::new(b'"', BACKSLASH)),
    ("'", Str::new(b'\'', BACKSLASH)),
];
const JAVA_STRINGS: &[(&str, Str)] = &[
    ("\"\"\"", Str::triple(b'"', BACKSLASH | MULTILINE)),
    ("\"", Str::new(b'"', BACKSLASH)),
    ("'", Str::new(b'\'', BACKSLASH)),
];
const JS_STRINGS: &[(&str, Str)] = &[
    ("`", Str::new(b'`', BACKSLASH | MULTILINE | DOLLAR_BRACE)),
    ("\"", Str::new(b'"', BACKSLASH)),
    ("'", Str::new(b'\'', BACKSLASH)),
];
const PS_STRINGS: &[(&str, Str)] = &[
    ("\"", Str::new(b'"', BACKTICK | DOUBLED | MULTILINE | VARS | DOLLAR_PAREN)),
    ("'", Str::new(b'\'', DOUBLED | MULTILINE)),
];
const SHELL_STRINGS: &[(&str, Str)] = &[
    ("$'", Str::new(b'\'', BACKSLASH | MULTILINE)),
    ("'", Str::new(b'\'', MULTILINE)),
    ("\"", Str::new(b'"', BACKSLASH | MULTILINE | VARS | DOLLAR_PAREN)),
];
const GO_STRINGS: &[(&str, Str)] = &[
    ("`", Str::new(b'`', MULTILINE)),
    ("\"", Str::new(b'"', BACKSLASH)),
    ("'", Str::new(b'\'', BACKSLASH)),
];
const RUST_STRINGS: &[(&str, Str)] = &[("\"", Str::new(b'"', BACKSLASH | MULTILINE))];

/// Everything the C family shares.
const C_LIKE: Def = Def {
    line: &["//"],
    block: Some(C_BLOCK),
    doc_line: &["///"],
    doc_block: &["/**"],
    ..NONE
};
const SQL_LIKE: Def = Def { line: &["--"], block: Some(C_BLOCK), ..NONE };

const fn c_syntax(name: &'static str) -> Syntax {
    syntax(name, Some("//"), Some(C_BLOCK), BRACES_IN, BRACES_OUT)
}

/// In the order of [`Lang`].
static DEFS: [Def; 23] = [
    Def { syntax: syntax("Text", None, None, &[], &[]), kind: Kind::Plain, ..NONE },
    Def {
        syntax: syntax("PL/SQL", Some("--"), Some(C_BLOCK), SQL_IN, SQL_OUT),
        features: PLSQL | BIND | FOLD,
        strings: SQL_STRINGS,
        word_part: "$#",
        words: [PLSQL_KEYWORDS, PLSQL_TYPES, PLSQL_BUILTINS],
        ..SQL_LIKE
    },
    Def {
        syntax: syntax("T-SQL", Some("--"), Some(C_BLOCK), SQL_IN, SQL_OUT),
        features: TSQL | FOLD,
        nested: true,
        strings: TSQL_STRINGS,
        word_start: "#",
        word_part: "$#@",
        words: [TSQL_KEYWORDS, TSQL_TYPES, TSQL_BUILTINS],
        ..SQL_LIKE
    },
    Def {
        syntax: syntax("SQL", Some("--"), Some(C_BLOCK), SQL_IN, SQL_OUT),
        features: BIND | FOLD,
        strings: SQL_STRINGS,
        word_part: "$",
        words: [SQL_KEYWORDS, SQL_TYPES, SQL_BUILTINS],
        ..SQL_LIKE
    },
    Def {
        syntax: c_syntax("C#"),
        features: PREPROCESSOR,
        strings: CSHARP_STRINGS,
        word_start: "@",
        words: [CSHARP_KEYWORDS, CSHARP_TYPES, ""],
        ..C_LIKE
    },
    Def {
        syntax: c_syntax("C/C++"),
        features: PREPROCESSOR | CPP,
        strings: ESCAPED,
        words: [CPP_KEYWORDS, CPP_TYPES, CPP_BUILTINS],
        ..C_LIKE
    },
    Def {
        syntax: c_syntax("Java"),
        features: AT_NAME,
        strings: JAVA_STRINGS,
        word_start: "$",
        word_part: "$",
        words: [JAVA_KEYWORDS, JAVA_TYPES, ""],
        ..C_LIKE
    },
    Def {
        syntax: c_syntax("JavaScript"),
        features: REGEX | AT_NAME,
        strings: JS_STRINGS,
        word_start: "$#",
        word_part: "$",
        words: [JS_KEYWORDS, JS_TYPES, JS_BUILTINS],
        ..C_LIKE
    },
    Def {
        syntax: c_syntax("TypeScript"),
        features: REGEX | AT_NAME,
        strings: JS_STRINGS,
        word_start: "$#",
        word_part: "$",
        words: [TS_KEYWORDS, TS_TYPES, JS_BUILTINS],
        ..C_LIKE
    },
    Def {
        syntax: syntax("Python", Some("#"), None, &[":", "{", "(", "["], BRACES_OUT),
        features: PYTHON | AT_NAME,
        line: &["#"],
        words: [PYTHON_KEYWORDS, PYTHON_TYPES, PYTHON_BUILTINS],
        ..NONE
    },
    Def {
        syntax: syntax("PowerShell", Some("#"), Some(("<#", "#>")), BRACES_IN, BRACES_OUT),
        features: POWERSHELL | FOLD,
        line: &["#"],
        block: Some(("<#", "#>")),
        strings: PS_STRINGS,
        word_part: "-",
        words: [PS_KEYWORDS, PS_TYPES, ""],
        ..NONE
    },
    Def {
        syntax: syntax("Batch", Some("REM "), None, &["("], &[")"]),
        kind: Kind::Batch,
        features: FOLD,
        words: [BATCH_KEYWORDS, "", BATCH_BUILTINS],
        ..NONE
    },
    Def {
        syntax: syntax("Shell", Some("#"), None, &["{", "(", "then", "do", "else"], &["}", ")", "fi", "done", "esac", "else"]),
        features: SHELL,
        line: &["#"],
        strings: SHELL_STRINGS,
        word_part: "-",
        words: [SHELL_KEYWORDS, "", SHELL_BUILTINS],
        ..NONE
    },
    Def {
        syntax: syntax("JSON", None, None, BRACES_IN, BRACES_OUT),
        features: JSON,
        // Comments are not JSON, but common in settings files.
        line: &["//"],
        block: Some(C_BLOCK),
        strings: ESCAPED,
        words: ["true false null", "", ""],
        ..NONE
    },
    Def {
        syntax: syntax("XML", None, Some(XML_BLOCK), &[">"], &["</"]),
        kind: Kind::Markup { html: false },
        ..NONE
    },
    Def {
        syntax: syntax("HTML", None, Some(XML_BLOCK), &[">"], &["</"]),
        kind: Kind::Markup { html: true },
        ..NONE
    },
    Def {
        syntax: syntax("CSS", None, Some(C_BLOCK), BRACES_IN, BRACES_OUT),
        features: CSS,
        block: Some(C_BLOCK),
        strings: ESCAPED,
        word_start: "-",
        word_part: "-",
        ..NONE
    },
    Def {
        syntax: syntax("YAML", Some("#"), None, &[":", "|", ">", "-"], &[]),
        kind: Kind::Yaml,
        strings: &[("\"", Str::new(b'"', BACKSLASH | MULTILINE)), ("'", Str::new(b'\'', DOUBLED | MULTILINE))],
        words: ["true false null yes no on off True False Null TRUE FALSE NULL", "", ""],
        ..NONE
    },
    Def {
        syntax: syntax("INI", Some(";"), None, &[], &[]),
        kind: Kind::Ini,
        words: ["true false yes no on off", "", ""],
        ..NONE
    },
    Def { syntax: syntax("Markdown", None, Some(XML_BLOCK), &[], &[]), kind: Kind::Markdown, ..NONE },
    Def {
        syntax: c_syntax("Rust"),
        features: RUST,
        doc_line: &["///", "//!"],
        doc_block: &["/**", "/*!"],
        nested: true,
        strings: RUST_STRINGS,
        words: [RUST_KEYWORDS, RUST_TYPES, ""],
        ..C_LIKE
    },
    Def {
        syntax: c_syntax("Go"),
        strings: GO_STRINGS,
        doc_line: &[],
        doc_block: &[],
        words: [GO_KEYWORDS, GO_TYPES, GO_BUILTINS],
        ..C_LIKE
    },
    Def { syntax: syntax("Log", None, None, &[], &[]), kind: Kind::Log, ..NONE },
];

impl Lang {
    pub const ALL: [Lang; 23] = [
        Lang::Plain,
        Lang::PlSql,
        Lang::TSql,
        Lang::Sql,
        Lang::CSharp,
        Lang::Cpp,
        Lang::Java,
        Lang::JavaScript,
        Lang::TypeScript,
        Lang::Python,
        Lang::PowerShell,
        Lang::Batch,
        Lang::Shell,
        Lang::Json,
        Lang::Xml,
        Lang::Html,
        Lang::Css,
        Lang::Yaml,
        Lang::Ini,
        Lang::Markdown,
        Lang::Rust,
        Lang::Go,
        Lang::Log,
    ];

    pub(super) fn def(self) -> &'static Def {
        &DEFS[self as usize]
    }
    pub fn syntax(self) -> &'static Syntax {
        &self.def().syntax
    }

    /// The colour of a word, if the language knows it. Words past 64 units never are.
    pub(super) fn word(self, units: &[u16]) -> Option<Class> {
        type Table = HashMap<&'static [u8], Class, BuildHasherDefault<Fnv>>;
        static TABLES: [OnceLock<Table>; 23] = [const { OnceLock::new() }; 23];
        let def = self.def();
        let mut key = [0u8; 64];
        let key = key.get_mut(..units.len())?;
        for (k, &u) in key.iter_mut().zip(units) {
            *k = u8::try_from(u).ok()?;
            if def.has(FOLD) {
                k.make_ascii_lowercase();
            }
        }
        let table = TABLES[self as usize].get_or_init(|| {
            let classes = [Class::Keyword, Class::Type, Class::Builtin];
            let all = classes.iter().zip(def.words);
            all.flat_map(|(&c, list)| list.split_ascii_whitespace().map(move |w| (w.as_bytes(), c))).collect()
        });
        table.get(&*key).copied()
    }
}
