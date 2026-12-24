//! Word lists, compiled from each language's own reference. Lists of languages
//! that ignore case are in lower case.

pub(super) const SQL_KEYWORDS: &str = "add all alter and any as asc begin between by cascade case check column \
commit constraint create cross default delete desc distinct drop else end except exists fetch for foreign from \
full function grant group having in index inner insert intersect into is join key left like limit not null \
offset on or order outer over partition primary procedure references revoke right rollback row rows savepoint \
select set table then to trigger union unique update using values view when where while with";
pub(super) const SQL_TYPES: &str = "bigint binary bit blob boolean char character clob date datetime decimal \
double float int integer interval numeric real smallint text time timestamp varbinary varchar xml json";
pub(super) const SQL_BUILTINS: &str = "abs avg cast ceil ceiling coalesce concat count current_date \
current_time current_timestamp dense_rank extract floor lag lead length lower max min mod nullif position \
power rank round row_number substring sum trim upper";

pub(super) const PLSQL_KEYWORDS: &str = "accept access add all alter and any as asc authid begin between body \
bulk by cascade case check close cluster collect column comment commit compress connect constant constraint \
continue create cross current cursor declare default delete desc deterministic distinct drop each else elsif \
end exception exceptions exclusive execute exists exit fetch for forall foreign from full function goto grant \
group having identified if immediate in increment index indices inner insert instead intersect into is join \
key left level like limit lock loop merge minus mode modify natural new nocopy not nowait null of offline old \
on online open option or order others out outer over package partition pipe pipelined pragma primary prior \
private privileges procedure public raise range record ref references rename replace resource result_cache \
return returning reverse revoke right role rollback row rownum rows savepoint select sequence set share show \
start subtype successful synonym sysdate table then to trigger truncate type union unique update use user \
using validate values view when whenever where while with";
pub(super) const PLSQL_TYPES: &str = "bfile binary_double binary_float binary_integer blob boolean char \
character clob date dec decimal double float int integer interval long natural naturaln nchar nclob number \
numeric nvarchar2 pls_integer positive positiven raw real rowid simple_integer smallint string sys_refcursor \
timestamp urowid varchar varchar2 xmltype";
pub(super) const PLSQL_BUILTINS: &str = "abs add_months ascii avg bitand cast ceil chr coalesce concat convert \
count current_date current_timestamp dbms_lob dbms_lock dbms_output dbms_scheduler dbms_sql decode dense_rank \
empty_blob empty_clob extract floor greatest hextoraw initcap instr lag last_day lead least length listagg \
lower lpad ltrim max min mod months_between next_day nullif nvl nvl2 power raise_application_error rank \
rawtohex regexp_count regexp_instr regexp_like regexp_replace regexp_substr replace round row_number rpad \
rtrim sign sqlcode sqlerrm substr sum sys_context sys_guid systimestamp to_char to_clob to_date to_number \
to_timestamp translate trim trunc upper userenv utl_file utl_http utl_raw vsize";

pub(super) const TSQL_KEYWORDS: &str = "add all alter and any apply as asc authorization backup begin between \
break browse bulk by cascade case catch check checkpoint close clustered collate column commit compute \
constraint contains continue convert create cross current cursor database dbcc deallocate declare default \
delete deny desc distinct distributed drop else end errlvl escape except exec execute exists exit external \
fetch file for foreign freetext from full function go goto grant group having holdlock identity if in index \
inner insert intersect into is join key kill left like lineno load merge national nocheck nocount \
nonclustered not null of off offsets on open option or order outer output over percent pivot plan primary \
print proc procedure public raiserror read readtext reconfigure references replication restore restrict \
return returns revert revoke right rollback rowcount rowguidcol rule save schema select set setuser shutdown \
some statistics table tablesample textsize then throw to top tran transaction trigger truncate try union \
unique unpivot update updatetext use user using values varying view waitfor when where while with writetext";
pub(super) const TSQL_TYPES: &str = "bigint binary bit char date datetime datetime2 datetimeoffset decimal \
float geography geometry hierarchyid image int money nchar ntext numeric nvarchar real rowversion \
smalldatetime smallint smallmoney sql_variant sysname text time timestamp tinyint uniqueidentifier varbinary \
varchar xml";
pub(super) const TSQL_BUILTINS: &str = "abs avg cast ceiling charindex checksum choose coalesce concat \
concat_ws count datalength dateadd datediff datefromparts datename datepart day dense_rank eomonth \
error_line error_message error_number floor format getdate getutcdate iif isdate isnull isnumeric \
json_query json_value lag lead left len lower ltrim max min month newid nullif object_id openjson \
patindex quotename rank replace replicate reverse right round row_number rtrim scope_identity string_agg \
string_split stuff substring sum sysdatetime try_cast try_convert trim upper year";

pub(super) const CSHARP_KEYWORDS: &str = "abstract add alias and as ascending async await base break by case \
catch checked class const continue default delegate descending do else enum equals event explicit extern \
false file finally fixed for foreach from get global goto group if implicit in init interface internal into \
is join let lock managed nameof namespace new not notnull null on operator or orderby out override params \
partial private protected public readonly record ref remove required return sealed select set sizeof \
stackalloc static struct switch this throw true try typeof unchecked unmanaged unsafe using value var virtual \
volatile when where while with yield";
pub(super) const CSHARP_TYPES: &str = "bool byte char decimal double dynamic float int long nint nuint object \
sbyte short string uint ulong ushort void";

pub(super) const CPP_KEYWORDS: &str = "alignas alignof and asm auto break case catch class co_await co_return \
co_yield concept const const_cast consteval constexpr constinit continue decltype default delete do \
dynamic_cast else enum explicit export extern false final for friend goto if inline mutable namespace new \
noexcept not nullptr operator or override private protected public register reinterpret_cast requires \
restrict return sizeof static static_assert static_cast struct switch template this thread_local throw true \
try typedef typeid typename union using virtual volatile while xor _Alignas _Alignof _Atomic _Generic \
_Noreturn _Static_assert _Thread_local";
pub(super) const CPP_TYPES: &str = "bool char char8_t char16_t char32_t double float int long short signed \
unsigned void wchar_t size_t ssize_t ptrdiff_t intptr_t uintptr_t int8_t int16_t int32_t int64_t uint8_t \
uint16_t uint32_t uint64_t _Bool _Complex";
pub(super) const CPP_BUILTINS: &str = "abort assert calloc exit fclose fopen fprintf fread free fwrite malloc \
memcmp memcpy memmove memset printf realloc snprintf sprintf sscanf strcmp strlen strncmp strncpy";

pub(super) const JAVA_KEYWORDS: &str = "abstract assert break case catch class const continue default do else \
enum exports extends false final finally for goto if implements import instanceof interface module native new \
non-sealed null open opens package permits private protected provides public record requires return sealed \
static strictfp super switch synchronized this throw throws to transient transitive true try uses var \
volatile while with yield";
pub(super) const JAVA_TYPES: &str = "boolean byte char double float int long short void Boolean Byte \
Character Double Float Integer Long Object Short String";

pub(super) const JS_KEYWORDS: &str = "as async await break case catch class const continue debugger default \
delete do else export extends false finally for from function get if import in instanceof let new null of \
return set static super switch this throw true try typeof undefined var void while with yield";
pub(super) const JS_TYPES: &str = "Array BigInt Boolean Date Error Function Map Number Object Promise RegExp \
Set String Symbol WeakMap WeakSet";
pub(super) const JS_BUILTINS: &str = "Infinity JSON Math NaN Reflect clearInterval clearTimeout console \
decodeURIComponent document encodeURIComponent fetch globalThis isFinite isNaN parseFloat parseInt require \
setInterval setTimeout window";
pub(super) const TS_KEYWORDS: &str = "abstract accessor as asserts async await break case catch class const \
continue debugger declare default delete do else enum export extends false finally for from function get if \
implements import in infer instanceof interface is keyof let module namespace new null of out override \
private protected public readonly return satisfies set static super switch this throw true try type typeof \
undefined var void while with yield";
pub(super) const TS_TYPES: &str = "any bigint boolean never number object string symbol unknown Array BigInt \
Boolean Date Error Function Map Number Object Partial Pick Promise Readonly Record RegExp Set String Symbol \
WeakMap WeakSet";

pub(super) const PYTHON_KEYWORDS: &str = "False None True and as assert async await break case class continue \
def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise \
return try type while with yield";
pub(super) const PYTHON_TYPES: &str = "bool bytearray bytes complex dict float frozenset int list memoryview \
object set slice str tuple";
pub(super) const PYTHON_BUILTINS: &str = "abs aiter all anext any ascii bin breakpoint callable chr \
classmethod compile delattr dir divmod enumerate eval exec filter format getattr globals hasattr hash help \
hex id input isinstance issubclass iter len locals map max min next oct open ord pow print property range \
repr reversed round setattr sorted staticmethod sum super vars zip";

pub(super) const PS_KEYWORDS: &str = "begin break catch class continue data define do dynamicparam else \
elseif end enum exit filter finally for foreach from function hidden if in param process return static \
switch throw trap try until using var while";
pub(super) const PS_TYPES: &str = "array bool byte char datetime decimal double float guid hashtable int \
long object pscustomobject psobject regex scriptblock single string switch timespan void xml";

pub(super) const BATCH_KEYWORDS: &str = "call defined do else equ errorlevel exist for geq goto gtr if in leq \
lss neq not nul con";
pub(super) const BATCH_BUILTINS: &str = "assoc attrib break cd chcp chdir cls color copy date del dir echo \
endlocal erase exit find findstr ftype md mkdir mklink move path pause popd prompt pushd rd ren rename \
rmdir robocopy set setlocal shift start time timeout title type ver verify vol xcopy";

pub(super) const SHELL_KEYWORDS: &str = "case coproc do done elif else esac fi for function if in select then \
time until while";
pub(super) const SHELL_BUILTINS: &str = "alias bg bind break builtin cd command compgen complete continue \
declare dirs disown echo enable eval exec exit export false fc fg getopts hash help history jobs kill let \
local logout mapfile popd printf pushd pwd read readarray readonly return set shift shopt source suspend test \
times trap true type typeset ulimit umask unalias unset wait";

pub(super) const RUST_KEYWORDS: &str = "as async await break const continue crate dyn else enum extern false \
fn for gen if impl in let loop match mod move mut pub ref return self static struct super trait true type \
union unsafe use where while yield";
pub(super) const RUST_TYPES: &str = "Self bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 \
usize Box Option Result String Vec";

pub(super) const GO_KEYWORDS: &str = "break case chan const continue default defer else fallthrough false for \
func go goto if import interface iota map nil package range return select struct switch true type var";
pub(super) const GO_TYPES: &str = "any bool byte comparable complex64 complex128 error float32 float64 int \
int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr";
pub(super) const GO_BUILTINS: &str = "append cap clear close complex copy delete imag len make max min new \
panic print println real recover";
