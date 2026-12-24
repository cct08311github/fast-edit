use fastedit_core::syntax::{detect, lex, matching, Bracket, Cache, Class, Lang, Span, State, LOOKAHEAD, MAX_MARKS};
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if n == 0 { 0 } else { (self.0 >> 11) % n }
    }
    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len() as u64) as usize]
    }
}

/// For each language a made-up piece of code and, line by line, every span that is
/// not plain text. The letter before a span is its class (see `code`).
const SAMPLES: &[(Lang, &str, &str)] = &[
    (Lang::PlSql, r####"create or replace package body pkg as
  -- a comment /* not a block
  /* one /* not nested */ v_name varchar2(30) := 'O''Brien';
  procedure p(p_id in number) is
  begin
    select count(*) into v_n from "My Table" where id = :id and x = &x and y = &&sch.tab;
    dbms_output.put_line(q'[it's [ok]]' || nq'{a}' || q'!x'y!' || N'中' || q'<a>>' || q'((b))');
    for i in 1..10 loop null; end loop;
    :new.col := 1.5e-3;
  end;
end;
/
rem ignore 'this
  prompt hello"####, r####"k«create» k«or» b«replace» k«package» k«body» k«as»
c«-- a comment /* not a block»
c«/* one /* not nested */» t«varchar2» o«(» n«30» o«)» o«:=» s«'O» e«''» s«Brien'» o«;»
k«procedure» o«(» k«in» t«number» o«)» k«is»
k«begin»
k«select» b«count» o«(*)» k«into» k«from» i«"My Table"» k«where» o«=» v«:id» k«and» o«=» v«&x» k«and» o«=» v«&&sch» o«.» o«;»
b«dbms_output» o«.» o«(» s«q'[it's [ok]]'» o«||» s«nq'{a}'» o«||» s«q'!x'y!'» o«||» s«N'中'» o«||» s«q'<a>>'» o«||» s«q'((b))'» o«);»
k«for» k«in» n«1» o«..» n«10» k«loop» k«null» o«;» k«end» k«loop» o«;»
v«:new» o«.» o«:=» n«1.5e-3» o«;»
k«end» o«;»
k«end» o«;»
P«/»
c«rem ignore 'this»
c«prompt hello»"####),
    (Lang::TSql, r####"SET NOCOUNT ON;
/* outer /* inner */ still comment */ DECLARE @i int = 0, @@v nvarchar(max) = N'x''y';
SELECT TOP 10 [a ]] b], "c d" FROM dbo.#tmp WHERE @i >= 0x1F -- tail
GO
go 5 -- again
  got = 1"####, r####"k«SET» k«NOCOUNT» k«ON» o«;»
c«/* outer /* inner */ still comment */» k«DECLARE» v«@i» t«int» o«=» n«0» o«,» v«@@v» t«nvarchar» o«(» b«max» o«)» o«=» s«N'x» e«''» s«y'» o«;»
k«SELECT» k«TOP» n«10» i«[a » e«]]» i« b]» o«,» i«"c d"» k«FROM» o«.» k«WHERE» v«@i» o«>=» n«0x1F» c«-- tail»
P«GO»
P«go» n«5» c«-- again»
o«=» n«1»"####),
    (Lang::Sql, r####"select a::text, :p, 'multi
line' from t where x <> 1.5 limit 10"####, r####"k«select» o«::» t«text» o«,» v«:p» o«,» s«'multi»
s«line'» k«from» k«where» o«<>» n«1.5» k«limit» n«10»"####),
    (Lang::CSharp, r####"#if DEBUG
/// <summary>doc</summary>
//// plain
[Obsolete] public class @class { string a = @"c:\a ""q""
second"; var b = $"v={x + new[]{1}.Length:D2} {{lit}}\n"; char c = '\''; var r = """
raw "quoted" \n
"""; var i = $@"{y}\"; }
string bad = "open
#region x"####, r####"P«#if»
d«/// <summary>doc</summary>»
c«//// plain»
o«[» o«]» k«public» k«class» o«{» t«string» o«=» s«@"c:\a » e«""» s«q» e«""»
s«second"» o«;» k«var» o«=» s«$"v=» o«{» o«+» k«new» o«[]{» n«1» o«}.» o«:» o«}» s« » e«{{» s«lit» e«}}\n» s«"» o«;» t«char» o«=» s«'» e«\'» s«'» o«;» k«var» o«=» s«"""»
s«raw "quoted" \n»
s«"""» o«;» k«var» o«=» s«$@"» o«{» o«}» s«\"» o«;» o«}»
t«string» o«=» s«"ope» x«n»
P«#region»"####),
    (Lang::Cpp, r####"#include <vector>
  #  define M(x) "s" #x \
// comment \
still comment
int main() { auto s = R"xy(a )" b)xy" ; u8R"(q)"; char c = '\n'; long n = 1'000'000ULL; float f = .5f+1e+9; }
const char *p = "cont \
inued"; x = "open
/** doc */ /**/ /***/"####, r####"P«#include» s«<vector>»
P«#  define» o«(» o«)» s«"s"» o«#» o«\»
c«// comment \»
c«still comment»
t«int» o«()» o«{» k«auto» o«=» s«R"xy(a )" b)xy"» o«;» s«u8R"(q)"» o«;» t«char» o«=» s«'» e«\n» s«'» o«;» t«long» o«=» n«1'000'000ULL» o«;» t«float» o«=» n«.5f» o«+» n«1e+9» o«;» o«}»
k«const» t«char» o«*» o«=» s«"cont » e«\»
s«inued"» o«;» o«=» s«"ope» x«n»
d«/** doc */» c«/**/» c«/***/»"####),
    (Lang::Java, r####"@Override public static void main(String[] args) { var t = """
  "text" \t
  """; int x = 0x1F; /** d */ }"####, r####"a«@Override» k«public» k«static» t«void» o«(» t«String» o«[]» o«)» o«{» k«var» o«=» s«"""»
s«  "text" » e«\t»
s«  """» o«;» t«int» o«=» n«0x1F» o«;» d«/** d */» o«}»"####),
    (Lang::JavaScript, r####"const a = `x ${ b + `in ${ {c:1}.c } ner` } y
z \` ${d}`;
x = a / b / c; y = /[/]+\/"/g.test(s); return /re/;
s.replace(/>/g, '&gt;'); (1) / 2; arr[0] / 3; t = <a href="x">y</a>; <br />
@dec class A { #p = 'q\'' }"####, r####"k«const» o«=» s«`x » o«${» o«+» s«`in » o«${» o«{» o«:» n«1» o«}.» o«}» s« ner`» o«}» s« y»
s«z » e«\`» s« » o«${» o«}» s«`» o«;»
o«=» o«/» o«/» o«;» o«=» s«/[/]+\/"/g» o«.» o«(» o«);» k«return» s«/re/» o«;»
o«.» o«(» s«/>/g» o«,» s«'&gt;'» o«);» o«(» n«1» o«)» o«/» n«2» o«;» o«[» n«0» o«]» o«/» n«3» o«;» o«=» o«<» o«=» s«"x"» o«>» o«</» o«>;» o«<» o«/>»
a«@dec» k«class» o«{» o«=» s«'q» e«\'» s«'» o«}»"####),
    (Lang::TypeScript, r####"interface A<T> { readonly x: number; y?: string }
type F = keyof typeof obj;"####, r####"k«interface» o«<» o«>» o«{» k«readonly» o«:» t«number» o«;» o«?:» t«string» o«}»
k«type» o«=» k«keyof» k«typeof» o«;»"####),
    (Lang::Python, r####"@cache
def f(x: int = 3) -> str:
    """doc
    'still' """
    s = f"a {x!r:>{w}} {{b}} {d['k']}" + rb'\d' + F'''+'''+r'''{y}
z''' + 'open
    return None  # c"####, r####"a«@cache»
k«def» o«(» o«:» t«int» o«=» n«3» o«)» o«->» t«str» o«:»
s«"""doc»
s«    'still' """»
o«=» s«f"a » o«{» o«!» o«:>{» o«}}» s« » e«{{» s«b» e«}}» s« » o«{» o«[» s«'k'» o«]}» s«"» o«+» s«rb'\d'» o«+» s«F'''+'''» o«+» s«r'''{y}»
s«z'''» o«+» s«'ope» x«n»
k«return» k«None» c«# c»"####),
    (Lang::PowerShell, r####"<# block
comment #> param([string]$Name = "a `" $env:Path $(Get-Date -Format "y") ${x} ""q""")
Get-ChildItem -Path C:\x | ForEach-Object { $_.Name -eq 'it''s' } # c
$h = @"
"not end" $v
"@
$i = @'
$raw
'@ ; `" a#b"####, r####"c«<# block»
c«comment #>» k«param» o«([» t«string» o«]» v«$Name» o«=» s«"a » e«`"» s« » v«$env:Path» s« » o«$(» b«Get-Date» o«-Format» s«"y"» o«)» s« » v«${x}» s« » e«""» s«q» e«""» s«"» o«)»
b«Get-ChildItem» o«-Path» o«:\» o«|» b«ForEach-Object» o«{» v«$_» o«.» o«-eq» s«'it» e«''» s«s'» o«}» c«# c»
v«$h» o«=» s«@"»
s«"not end" » v«$v»
s«"@»
v«$i» o«=» s«@'»
s«$raw»
s«'@» o«;» e«`"» o«#»"####),
    (Lang::Batch, r####"@echo off
REM a "comment
:: another
:label
set "X=%PATH%;%~dp0;%1" & rem tail
if not exist !y! goto :eof
for %%i in (*.txt) do echo ^& %%i 100
echo "unbalanced"####, r####"o«@» b«echo»
c«REM a "comment»
c«:: another»
T«:label»
b«set» s«"X=%PATH%;%~dp0;%1"» o«&» c«rem tail»
k«if» k«not» k«exist» v«!y!» k«goto» o«:»
k«for» v«%%i» k«in» o«(*.» o«)» k«do» b«echo» e«^&» v«%%i» n«100»
b«echo» s«"unbalanced»"####),
    (Lang::Shell, r####"#!/bin/bash
if [ $# -gt 0 ]; then echo "a $HOME ${b} $(ls "x y") \$no" 'lit $x
more' \' a#b # comment
cat <<-'END' >out
	body $x "
	END
echo $((1<<2)) `date` $'\n'
fi"####, r####"c«#!/bin/bash»
k«if» o«[» v«$#» o«-» n«0» o«];» k«then» b«echo» s«"a » v«$HOME» s« » v«${b}» s« » o«$(» s«"x y"» o«)» s« » e«\$» s«no"» s«'lit $x»
s«more'» e«\'» o«#» c«# comment»
s«<<-'END'» o«>»
s«	body $x "»
s«	END»
b«echo» o«$((» n«1» o«<<» n«2» o«))» o«`» o«`» s«$'» e«\n» s«'»
k«fi»"####),
    (Lang::Json, r####"{"a": "b\n\u0041", "c" : [1.5e+3, true, null, {}], // note
 "not key" }"####, r####"o«{» y«"a"» o«:» s«"b» e«\n\u» s«0041"» o«,» y«"c"» o«:» o«[» n«1.5e+3» o«,» k«true» o«,» k«null» o«,» o«{}],» c«// note»
s«"not key"» o«}»"####),
    (Lang::Xml, r####"<?xml version="1.0"?>
<!DOCTYPE r [ ]>
<r xmlns:a='u' b="x
y">text &amp; more<!-- c
c --><![CDATA[<x>]]><a:b/></r>
a < b & c"####, r####"P«<?xml version="1.0"?>»
P«<!DOCTYPE r [ ]>»
T«<r» a«xmlns:a» o«=» s«'u'» s«b» o«=» s«"x»
s«y"» T«>» e«&amp;» c«<!-- c»
c«c -->» P«<![CDATA[» s«<x>]]>» T«<a:b/></r>»
"####),
    (Lang::Html, r####"<!DOCTYPE html><div class=big id="a">hi</div>
<script type="module">let s = "</p>"; // c </script><p>
<style>
 a:hover { color: #fff; }
</STYLE>x<scripts>var</scripts>
<script/>var"####, r####"P«<!DOCTYPE html>» T«<div» a«class» o«=» s«big» a«id» o«=» s«"a"» T«>» T«</div>»
T«<script» a«type» o«=» s«"module"» T«>» k«let» o«=» s«"</p>"» o«;» c«// c » T«</script><p>»
T«<style>»
T«a» o«:» T«hover» o«{» y«color» o«:» n«#fff» o«;» o«}»
T«</STYLE>» T«<scripts>» T«</scripts>»
T«<script/>»"####),
    (Lang::Css, r####"@media (max-width: 10px) {
  .a > #b:hover::after { margin: -1.5em 0 !important; color: #00ff00 }
}
/* c */ h1, p[data-x="y"] { font-family: "Seg", serif; --v: 2% }"####, r####"P«@media» o«(» y«max-width» o«:» n«10px» o«)» o«{»
T«.a» o«>» T«#b» o«:» T«hover» o«::» T«after» o«{» y«margin» o«:» n«-1.5em» n«0» k«!important» o«;» y«color» o«:» n«#00ff00» o«}»
o«}»
c«/* c */» T«h1» o«,» T«p» o«[» T«data-x» o«=» s«"y"» o«]» o«{» y«font-family» o«:» s«"Seg"» o«,» o«;» y«--v» o«:» n«2%» o«}»"####),
    (Lang::Yaml, r####"---
key: value # c
- name: "q\"" : x
  list: [a, 'b''c', 3, true]
  anchor: &x !tag *x
  url: http://h/#f
  block: |-
    line: not key # not comment

    more
  after: 1
"quoted key": >
  text
done: yes"####, r####"P«---»
y«key» o«:» c«# c»
o«-» y«name» o«:» s«"q» e«\"» s«"» o«:»
y«list» o«:» o«[» o«,» s«'b» e«''» s«c'» o«,» n«3» o«,» k«true» o«]»
y«anchor» o«:» v«&x» t«!tag» v«*x»
y«url» o«:»
y«block» o«:» o«|-»
s«line: not key # not comment»

s«more»
y«after» o«:» n«1»
y«"quoted key"» o«:» o«>»
s«text»
y«done» o«:» k«yes»"####),
    (Lang::Ini, r####"; c
# c2
[section a]
key = value ; not a comment
n.b:42
flag=true
long = a \
  b=c
z = 1"####, r####"c«; c»
c«# c2»
T«[section a]»
y«key» o«=»
y«n.b» o«:» n«42»
y«flag» o«=» k«true»
y«long» o«=»

y«z» o«=» n«1»"####),
    (Lang::Markdown, r####"# Title `x`
Some **bold**, *em*, _em2_, snake_case_word, `code` and ``a`b``.
- item [link](http://a/b) ![img](p.png) <http://c> http://d.e/f
> quote
1. one \* not
```rust
let x = "**no**";
  ```
---
after * a * b"####, r####"h«# Title `x`»
m«**bold**» m«*em*» m«_em2_» s«`code`» s«``a`b``»
o«-» l«[link](http://a/b)» l«![img](p.png)» l«http://c» l«http://d.e/f»
c«> quote»
o«1.» e«\*»
s«```rust»
s«let x = "**no**";»
s«```»
o«---»
"####),
    (Lang::Rust, r####"//! crate doc
/// item doc
#[derive(Clone)] /* a /* nested */ b */ fn f<'a>(x: &'a str) -> char { let c = 'x'; let d = '\n';
println!("{x} 
two"); let r = r#"a "q" b"#; br"c"; b'd'; r#type; 'outer: loop { if a != b {} } }"####, r####"d«//! crate doc»
d«/// item doc»
P«#» o«[» o«(» o«)]» c«/* a /* nested */ b */» k«fn» o«<» v«'a» o«>(» o«:» o«&» v«'a» t«str» o«)» o«->» t«char» o«{» k«let» o«=» s«'x'» o«;» k«let» o«=» s«'» e«\n» s«'» o«;»
b«println!» o«(» s«"{x} »
s«two"» o«);» k«let» o«=» s«r#"a "q" b"#» o«;» s«br"c"» o«;» s«b'd'» o«;» o«#» k«type» o«;» v«'outer» o«:» k«loop» o«{» k«if» o«!=» o«{}» o«}» o«}»"####),
    (Lang::Go, r####"func f(s string) (int, error) { r := 'a'; t := `raw
\n "x"`; return len(s), nil } // c"####, r####"k«func» o«(» t«string» o«)» o«(» t«int» o«,» t«error» o«)» o«{» o«:=» s«'a'» o«;» o«:=» s«`raw»
s«\n "x"`» o«;» k«return» b«len» o«(» o«),» k«nil» o«}» c«// c»"####),
    (Lang::Log, r####"2024-01-02T10:11:12.345+08:00 ERROR [main] failed: "x y" 42 at http://h/p
WARN warn INFO DEBUG abc123 10.0.0.1 FATAL it's"####, r####"n«2024-01-02T10:11:12.345+08:00» x«ERROR» s«"x y"» n«42» l«http://h/p»
w«WARN» k«INFO» c«DEBUG» n«10.0.0.1» x«FATAL»"####),
    (Lang::Plain, r####"select (1) "x" # y"####, r####""####),];

fn code(c: Class) -> char {
    match c {
        Class::Plain => 'p',
        Class::Comment => 'c',
        Class::DocComment => 'd',
        Class::String => 's',
        Class::Escape => 'e',
        Class::Number => 'n',
        Class::Keyword => 'k',
        Class::Type => 't',
        Class::Builtin => 'b',
        Class::Operator => 'o',
        Class::Preprocessor => 'P',
        Class::Variable => 'v',
        Class::Identifier => 'i',
        Class::Tag => 'T',
        Class::Attribute => 'a',
        Class::Key => 'y',
        Class::Heading => 'h',
        Class::Emphasis => 'm',
        Class::Link => 'l',
        Class::Warning => 'w',
        Class::Error => 'x',
    }
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Spans are in order, cover the text, do not overlap and keep surrogate pairs whole.
fn check(spans: &[Span], text: &[u16]) {
    let mut at = 0;
    for s in spans {
        assert_eq!(s.start, at, "{spans:?}");
        assert!(s.end > s.start, "{spans:?}");
        at = s.end;
        let end = s.end as usize;
        if end < text.len() && (0xDC00..0xE000).contains(&text[end]) {
            assert!(!(0xD800..0xDC00).contains(&text[end - 1]), "split pair in {spans:?} of {text:?}");
        }
    }
    assert_eq!(at as usize, text.len(), "{spans:?}");
}

fn colour(lang: Lang, state: State, text: &[u16]) -> (State, Vec<Span>) {
    let mut spans = vec![];
    let state = lex(lang, state, text, &[], true, Some(&mut spans));
    check(&spans, text);
    (state, spans)
}

fn shown(lang: Lang, source: &str) -> String {
    let mut state = State::default();
    let lines: Vec<String> = source
        .split('\n')
        .map(|line| {
            let text = units(line);
            let (next, spans) = colour(lang, state, &text);
            state = next;
            let part = |s: &Span| String::from_utf16_lossy(&text[s.start as usize..s.end as usize]);
            let marked = spans.iter().filter(|s| s.class != Class::Plain);
            marked.map(|s| format!("{}«{}»", code(s.class), part(s))).collect::<Vec<_>>().join(" ")
        })
        .collect();
    lines.join("\n")
}

#[test]
fn samples_of_every_language() {
    for &(lang, source, want) in SAMPLES {
        let got = shown(lang, source);
        for (n, (g, w)) in got.split('\n').zip(want.split('\n')).enumerate() {
            assert_eq!(g, w, "{lang:?} line {}", n + 1);
        }
        assert_eq!(got, want, "{lang:?}");
    }
    for lang in Lang::ALL {
        assert!(SAMPLES.iter().any(|s| s.0 == lang), "no sample of {lang:?}");
    }
}

/// Fragments that open, close and confuse all sorts of constructs.
const BITS: &[&str] = &[
    "a", "b1", "_", " ", "  ", "\t", "\r", "\"", "'", "`", "\\", "/", "*", "-", "--", "//", "/*", "*/", "<!--", "-->",
    "<", ">", "</", "/>", "=", ":", "::", ";", ",", ".", "..", "#", "##", "@", "$", "%", "&", "!", "?", "|", "^", "~",
    "+", "(", ")", "[", "]", "{", "}", "${", "$(", "{{", "}}", "q'", "nq'[", "]'", "N'", "R\"x(", ")x\"", "r#\"",
    "\"#", "\"\"\"", "'''", "@\"", "$\"", "f\"", "rb'", "<<E", "E", "<<-'END'", "END", "@'", "'@", "<script>",
    "</script>", "<style>", "</style>", "<a x=", "go", "GO", "rem", "REM", "select", "if", "SELECT", "#include",
    "0x1F", "1.5e+3", "9", "http://", "```", "~~~", "**", "__", "](", "- ", "key: ", "|-", "&x;", "<?", "?>",
    "<![CDATA[", "]]>", "中", "許功蓋", "😀", "é", "\u{3000}", "\u{FEFF}", "ERROR", "2024-01-02 ", "url(",
];

fn random_line(r: &mut Rng, most: u64) -> String {
    let n = r.below(most);
    let long = |r: &mut Rng| {
        // Runs longer than any lookahead.
        let unit = r.pick(&["x", "7", " ", "-", "*", "[", "a.", "http://h/", "%", "#", "`", "<", "😀", "中"]);
        unit.repeat((r.below(400) + 1) as usize)
    };
    (0..n).map(|_| if r.below(60) == 0 { long(r) } else { r.pick(BITS).to_string() }).collect()
}

/// Colours `text` in rows cut at `cuts`, the way a long line is shown.
fn in_rows(lang: Lang, state: State, text: &[u16], cuts: &[usize]) -> (State, Vec<Span>) {
    let (mut state, mut all, mut from) = (state, Vec::<Span>::new(), 0);
    for (k, &to) in cuts.iter().chain([&text.len()]).enumerate() {
        let row = &text[from..to];
        let rest = &text[to..text.len().min(to + LOOKAHEAD)];
        let mut spans = vec![];
        state = lex(lang, state, row, rest, k == cuts.len(), Some(&mut spans));
        check(&spans, row);
        for s in spans {
            let s = Span { start: s.start + from as u32, end: s.end + from as u32, class: s.class };
            match all.last_mut() {
                Some(last) if last.class == s.class => last.end = s.end,
                _ => all.push(s),
            }
        }
        from = to;
    }
    (state, all)
}

fn boundaries(text: &[u16]) -> Vec<usize> {
    (0..=text.len()).filter(|&i| i == text.len() || !(0xDC00..0xE000).contains(&text[i])).collect()
}

#[test]
fn a_row_cut_anywhere_colours_like_the_whole_line() {
    for &(lang, source, _) in SAMPLES {
        let mut state = State::default();
        for line in source.split('\n') {
            let text = units(line);
            let whole = colour(lang, state, &text);
            for cut in boundaries(&text) {
                assert_eq!(in_rows(lang, state, &text, &[cut]), whole, "{lang:?} {line:?} at {cut}");
            }
            let each = boundaries(&text);
            assert_eq!(in_rows(lang, state, &text, &each), whole, "{lang:?} {line:?} unit by unit");
            state = whole.0;
        }
    }
}

#[test]
fn random_cuts_of_random_lines() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..60_000 {
        let lang = Lang::ALL[round % Lang::ALL.len()];
        let mut state = State::default();
        for _ in 0..4 {
            let line = random_line(&mut r, 30);
            let text = units(&line);
            let whole = colour(lang, state, &text);
            let ok = boundaries(&text);
            let mut cuts: Vec<usize> = (0..r.below(8) + 1).map(|_| ok[r.below(ok.len() as u64) as usize]).collect();
            cuts.sort();
            assert_eq!(in_rows(lang, state, &text, &cuts), whole, "{lang:?} {line:?} cut at {cuts:?} from {state:?}");
            state = whole.0;
        }
    }
}

const B: Access = Access::Block;
fn no() -> AtomicBool {
    AtomicBool::new(false)
}
fn snapshot(bytes: Vec<u8>, enc: Enc) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(bytes, enc), enc)
}
fn all(s: &Snapshot) -> Vec<u8> {
    let mut v = vec![];
    s.read_into(0, s.len(), &mut v).unwrap();
    v
}

/// The state at each line start, computed from the top without any cache.
fn line_states(lang: Lang, s: &Snapshot) -> Vec<(u64, State)> {
    let (bytes, mut state, mut at) = (all(s), State::default(), 0);
    let mut out = vec![];
    while at < bytes.len() {
        out.push((at as u64, state));
        let next = s.enc.after_nth_newline(&bytes[at..], 1);
        let line = next.map_or(bytes.len() - at, |n| n - s.enc.unit());
        let text = s.enc.decode(&bytes[at..at + line]).text;
        state = lex(lang, state, &text, &[], next.is_some(), None);
        at += next.unwrap_or(line);
    }
    out.push((at as u64, state));
    out
}

fn document(r: &mut Rng, lines: u64, long: u64) -> String {
    let mut s = String::new();
    for _ in 0..lines {
        let most = if r.below(50) == 0 { long } else { 12 };
        s += &random_line(r, most);
        s += if r.below(4) == 0 { "\r\n" } else { "\n" };
    }
    s
}

/// The last character start at or before `p`.
fn floor(bytes: &[u8], enc: Enc, p: usize) -> usize {
    let text = enc.decode(bytes);
    let i = text.offsets.partition_point(|&o| o as usize <= p) - 1;
    text.offsets[i] as usize
}

#[test]
fn states_after_edits_equal_states_from_the_top() {
    let inserts = [
        "/*", "*/", "'", "\"", "`", "\n", "x", "--", "q'[", "]'", "\"\"\"", "<!--", "-->", "```\n", "<script>", "${",
        "}", "@'\n", "<<E\n", "E\n",
    ];
    for (round, &lang) in Lang::ALL.iter().enumerate() {
        let mut r = Rng(0x2545_F491_4F6C_DD1D + round as u64);
        let enc = [Enc::Utf8, Enc::Utf16Le, Enc::Utf8, Enc::Utf16Be, Enc::Gb18030][round % 5];
        let start = document(&mut r, 120, 500);
        let mut doc = Document::new(snapshot(enc.encode(&start).unwrap(), enc));
        let mut cache = Cache::with_limits(lang, doc.revision(), 100, if round % 3 == 0 { 24 } else { MAX_MARKS });
        for step in 0..60 {
            let bytes = all(doc.snapshot());
            let a = floor(&bytes, enc, r.below(bytes.len() as u64 + 1) as usize);
            let mut b = a;
            if r.below(3) == 0 {
                b = floor(&bytes, enc, (a + r.below(400) as usize).min(bytes.len())).max(a);
            }
            let text = if r.below(4) == 0 { "" } else { r.pick(&inserts) };
            let new = enc.encode(text).unwrap();
            doc.edit(a as u64, b as u64, &new, a as u64, EditKind::Single);
            cache.edit(doc.revision(), a as u64, b as u64, (a + new.len()) as u64);
            // Sometimes several changes pile up, and often only part is computed.
            if r.below(3) == 0 {
                continue;
            }
            let len = doc.snapshot().len();
            let upto = if r.below(2) == 0 { len } else { r.below(len + 1) };
            assert!(cache.advance(doc.snapshot(), upto, &no()).unwrap());
            assert!(cache.verified_to() >= upto);
            for &(at, state) in &line_states(lang, doc.snapshot()) {
                if at <= cache.verified_to() {
                    let got = cache.state_at(doc.snapshot(), at, B).unwrap();
                    assert!(got.exact);
                    assert_eq!(got.state, state, "{lang:?} {enc:?} step {step} at {at}");
                }
            }
        }
        // And what undo leaves behind.
        doc.undo(0);
        cache.reset(doc.revision());
        assert!(cache.advance(doc.snapshot(), u64::MAX, &no()).unwrap());
        let &(at, state) = line_states(lang, doc.snapshot()).last().unwrap();
        assert_eq!(cache.state_at(doc.snapshot(), at, B).unwrap().state, state);
    }
}

#[test]
fn a_comment_opened_at_the_top_is_followed_to_the_end() {
    let body = "select 1 from t; -- row\n".repeat(20_000);
    let mut doc = Document::new(snapshot(body.into_bytes(), Enc::Utf8));
    let mut cache = Cache::new(Lang::Sql, 0);
    assert!(cache.advance(doc.snapshot(), u64::MAX, &no()).unwrap());
    assert!(cache.marks() > 20);
    let last = |c: &Cache, d: &Document| c.state_at(d.snapshot(), d.snapshot().len(), B).unwrap();
    assert_eq!(last(&cache, &doc).state, State::default());
    // Opening a comment changes everything below; closing it restores it.
    for (at, text, open) in [(0, "/*", true), (2, "*/", false)] {
        doc.edit(at, at, text.as_bytes(), at, EditKind::Single);
        cache.edit(doc.revision(), at, at, at + 2);
        assert!(!last(&cache, &doc).exact);
        assert!(cache.advance(doc.snapshot(), u64::MAX, &no()).unwrap());
        let end = last(&cache, &doc);
        assert!(end.exact);
        assert_eq!(end.state != State::default(), open);
    }
}

#[test]
fn guesses_say_so_and_forks_are_taken_back() {
    let body = "int a; /* x */\n".repeat(60_000);
    let mut doc = Document::new(snapshot(body.into_bytes(), Enc::Utf8));
    let mut cache = Cache::new(Lang::Cpp, 0);
    let far = doc.snapshot().line_start(50_000, B).unwrap();
    let guess = cache.state_at(doc.snapshot(), far, B).unwrap();
    assert!(!guess.exact);
    assert_eq!(guess.state, State::default());

    // Untouched document: all of the fork's work is taken.
    let mut work = cache.fork();
    assert!(work.advance(doc.snapshot(), far, &no()).unwrap());
    assert!(cache.absorb(work));
    assert!(cache.state_at(doc.snapshot(), far, B).unwrap().exact);

    // Changed while the fork worked: only what lies before the change is taken.
    let mut cache = Cache::new(Lang::Cpp, doc.revision());
    let mut work = cache.fork();
    assert!(work.advance(doc.snapshot(), far, &no()).unwrap());
    let at = doc.snapshot().line_start(30_000, B).unwrap();
    doc.edit(at, at, b"/*", at, EditKind::Single);
    cache.edit(doc.revision(), at, at, at + 2);
    assert!(!cache.absorb(work));
    assert!(cache.verified_to() > at / 2 && cache.verified_to() < at);
    assert!(cache.advance(doc.snapshot(), u64::MAX, &no()).unwrap());
    let truth = line_states(Lang::Cpp, doc.snapshot()).last().unwrap().1;
    assert_eq!(cache.state_at(doc.snapshot(), doc.snapshot().len(), B).unwrap().state, truth);

    // A fork that was superseded is ignored.
    let old = cache.fork();
    let _new = cache.fork();
    assert!(!cache.absorb(old));
    // Cancelling stops at once and keeps what there is.
    let mut fresh = Cache::new(Lang::Cpp, 0);
    assert!(!fresh.advance(doc.snapshot(), u64::MAX, &AtomicBool::new(true)).unwrap());
    assert_eq!(fresh.verified_to(), 0);
}

#[test]
fn saved_states_stay_within_their_limit() {
    let mut r = Rng(7);
    let mut bytes = document(&mut r, 3000, 2000).into_bytes();
    bytes.extend("x".repeat(300_000).bytes());
    let snap = snapshot(bytes, Enc::Utf8);
    let mut cache = Cache::with_limits(Lang::Python, 0, 64, 16);
    assert!(cache.advance(&snap, u64::MAX, &no()).unwrap());
    assert!(cache.marks() <= 16, "{}", cache.marks());
    let &(at, state) = line_states(Lang::Python, &snap).last().unwrap();
    assert_eq!(cache.state_at(&snap, at, B).unwrap().state, state);
}

#[test]
fn a_very_long_line_is_followed_across_reads() {
    // Longer than one read, with a comment that opens and closes inside it, in
    // encodings whose characters straddle the read boundaries.
    for enc in Enc::ALL {
        let line = format!("{}/*{}*/ \"tail", "中a".repeat(50_000), "許y".repeat(50_000));
        let snap = snapshot(enc.encode(&line).unwrap(), enc);
        let mut cache = Cache::new(Lang::Cpp, 0);
        assert!(cache.advance(&snap, u64::MAX, &no()).unwrap());
        assert!(cache.marks() > 3);
        let whole = lex(Lang::Cpp, State::default(), &units(&line), &[], false, None);
        assert_eq!(cache.state_at(&snap, snap.len(), B).unwrap().state, whole, "{enc:?}");
    }
}

#[test]
fn hostile_input_does_not_panic() {
    let mut r = Rng(99);
    for lang in Lang::ALL {
        // Random units, lone surrogates included.
        let mut state = State::default();
        for _ in 0..300 {
            let text: Vec<u16> = (0..r.below(200))
                .map(|_| if r.below(2) == 0 { r.below(128) as u16 } else { r.below(0x10000) as u16 })
                .collect();
            let mut spans = vec![];
            state = lex(lang, state, &text, &[], r.below(2) == 0, Some(&mut spans));
            check(&spans, &text);
        }
    }
    // Deep nesting and endless openers, on one line.
    let nasty = [
        "(", "`${", "f'{", "$\"{", "\"$(", "/*", "<", "[", "*a ", "a:", "\"", "'", "<<", "{-", "- ", "q'", "[](", "` ``",
    ];
    for piece in nasty {
        let text = units(&piece.repeat(200_000 / piece.len()));
        for lang in Lang::ALL {
            let mut spans = vec![];
            let state = lex(lang, State::default(), &text, &[], true, Some(&mut spans));
            check(&spans, &text);
            lex(lang, state, &units("x"), &[], true, None);
        }
    }
}

#[test]
fn hostile_bytes_do_not_panic_in_the_cache_or_bracket_search() {
    let mut r = Rng(98);
    for (round, &lang) in Lang::ALL.iter().enumerate() {
        // Random bytes in every encoding, through the cache and the bracket search.
        let enc = Enc::ALL[round % Enc::ALL.len()];
        let bytes: Vec<u8> = (0..20_000).map(|_| if r.below(20) == 0 { b'\n' } else { r.below(256) as u8 }).collect();
        let snap = snapshot(bytes, enc);
        let mut cache = Cache::with_limits(lang, 0, 128, 32);
        assert!(cache.advance(&snap, u64::MAX, &no()).unwrap());
        for _ in 0..50 {
            let at = r.below(snap.len()) & !1;
            matching(&cache, &snap, at, 5000, &no()).unwrap();
            cache.state_at(&snap, at, B).unwrap();
        }
    }
}

#[test]
fn brackets_ignore_strings_and_comments() {
    let s = "f(a[0], \")\" /* ) */, {b: '}'}) // )\n  ( x\n) ]";
    let snap = snapshot(s.as_bytes().to_vec(), Enc::Utf8);
    let cache = Cache::new(Lang::JavaScript, 0);
    let find = |at: usize| matching(&cache, &snap, at as u64, 1000, &no()).unwrap();
    let at = |needle: &str| s.find(needle).unwrap();
    let close = at("}) //") + 1;
    for (a, b) in [(1, close), (at("["), at("]")), (at("{b"), close - 1), (at("( x"), at("\n)") + 1)] {
        assert_eq!(find(a), Bracket::Match(b as u64), "{a}");
        assert_eq!(find(b), Bracket::Match(a as u64), "{b}");
    }
    for needle in ["\")\"", "/* )", "'}'", "// )"] {
        let inside = at(needle) + needle.find([')', '}']).unwrap();
        assert_eq!(find(inside), Bracket::NotBracket, "{needle}");
    }
    assert_eq!(find(0), Bracket::NotBracket);
    assert_eq!(find(s.len() - 1), Bracket::Unmatched);
    assert_eq!(find(s.len()), Bracket::NotBracket);
    // Braces of an interpolation match each other.
    let s = "`${ {a:1} }`";
    let snap = snapshot(s.as_bytes().to_vec(), Enc::Utf8);
    assert_eq!(matching(&cache, &snap, 2, 100, &no()).unwrap(), Bracket::Match(10));
    assert_eq!(matching(&cache, &snap, 10, 100, &no()).unwrap(), Bracket::Match(2));
}

#[test]
fn bracket_search_is_bounded_and_works_far_apart() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Big5] {
        let body = "  call(x, \")\"); /* ( */\n".repeat(20_000);
        let s = format!("{{\n{body}}}\n)");
        let snap = snapshot(enc.encode(&s).unwrap(), enc);
        let u = enc.unit() as u64;
        let (open, close) = (0, snap.len() - 3 * u);
        let mut cache = Cache::new(Lang::Cpp, 0);
        let find = |c: &Cache, at, limit| matching(c, &snap, at, limit, &no()).unwrap();
        // Without saved states the far end can only be judged within the limit.
        assert_eq!(find(&cache, close, 1 << 30), Bracket::Match(open), "{enc:?}");
        assert_eq!(find(&cache, close, 1000), Bracket::TooFar);
        assert!(cache.advance(&snap, u64::MAX, &no()).unwrap());
        assert_eq!(find(&cache, open, 1 << 30), Bracket::Match(close));
        assert_eq!(find(&cache, close, 1 << 30), Bracket::Match(open));
        assert_eq!(find(&cache, open, 1000), Bracket::TooFar);
        assert_eq!(find(&cache, close, 1000), Bracket::TooFar);
        assert_eq!(find(&cache, snap.len() - u, 1 << 30), Bracket::Unmatched);
        assert_eq!(matching(&cache, &snap, open, 1 << 30, &AtomicBool::new(true)).unwrap(), Bracket::Cancelled);
    }
}

#[test]
fn the_language_of_a_file() {
    let oracle = "-- x\ncreate or replace package p as\n  v varchar2(10);\n";
    let microsoft = "SET NOCOUNT ON\nGO\nDECLARE @a int\n";
    for (name, head, want) in [
        ("C:\\work\\a.PKB", "", Lang::PlSql),
        ("a.sql", oracle, Lang::PlSql),
        ("a.sql", microsoft, Lang::TSql),
        ("a.sql", "select * from t;\n", Lang::Sql),
        // Marks inside comments and strings do not count, and both together decide nothing.
        ("a.sql", "select 'varchar2' -- dbms_output\n/* @@ */\n", Lang::Sql),
        ("a.sql", "declare @x varchar2(1)\n", Lang::Sql),
        ("script", microsoft, Lang::TSql),
        ("run", "#!/usr/bin/env python3\n", Lang::Python),
        ("run", "#!/bin/sh -e\n", Lang::Shell),
        ("run", "#!/usr/bin/env -S node --x\n", Lang::JavaScript),
        ("data", "\u{FEFF}<?xml version=\"1.0\"?>", Lang::Xml),
        ("page", "\n<!DOCTYPE HTML>", Lang::Html),
        ("x.unknown", "<?xml ?>", Lang::Xml),
        ("x.unknown", microsoft, Lang::Plain),
        ("notes.txt", "#!/bin/sh", Lang::Plain),
        ("/home/u/.bashrc", "", Lang::Shell),
        ("a.cs", "", Lang::CSharp),
        ("a.tsx", "", Lang::TypeScript),
        ("a.log", "", Lang::Log),
        ("a.properties", "", Lang::Ini),
        ("README.md", "", Lang::Markdown),
        ("", "", Lang::Plain),
    ] {
        assert_eq!(detect(name, head), want, "{name:?} {head:?}");
    }
}

#[test]
fn every_language_describes_its_comments() {
    for lang in Lang::ALL {
        let s = lang.syntax();
        assert!(!s.name.is_empty());
        // What is declared as a comment is coloured as one.
        let class = |text: &str| colour(lang, State::default(), &units(text)).1[0].class;
        if let Some(line) = s.line_comment {
            assert_eq!(class(&format!("{line}note")), Class::Comment, "{lang:?}");
        }
        if let Some((open, close)) = s.block_comment {
            assert_eq!(class(&format!("{open} note {close}")), Class::Comment, "{lang:?}");
        }
    }
}
