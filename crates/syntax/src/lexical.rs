//! Highlighting for languages without a tree-sitter grammar here.
//!
//! A grammar for a rarely used language can weigh more than ten megabytes. These
//! languages are described by a few lines each instead (how they write comments and
//! strings, their keywords), and one small scanner colors all of them. It knows words,
//! not structure, so bracket matching and Expand Selection need a real grammar.
//!
//! Only the lines on screen are scanned, from what is open at their start (a block
//! comment, a string over several lines). That is remembered for every line and
//! forgotten from an edit onwards.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;

use ropey::Rope;

/// Files larger than this are shown without colors: the first look at the end of a
/// file scans all of it.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// Only this much of a line is scanned.
const MAX_LINE_BYTES: usize = 16 * 1024;

/// What the scanner reports, by capture index.
pub(crate) const CAPTURES: &[&str] = &[
    "comment", "string", "number", "keyword", "type", "function", "constant",
];
const COMMENT: u32 = 0;
const STRING: u32 = 1;
const NUMBER: u32 = 2;
const KEYWORD: u32 = 3;
const TYPE: u32 = 4;
const FUNCTION: u32 = 5;
const CONSTANT: u32 = 6;

/// A string or a block comment: how it opens and closes.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub open: &'static str,
    pub close: &'static str,
    /// The character that makes the next one ordinary.
    pub escape: Option<char>,
    /// Goes on over line ends; otherwise it ends with the line.
    pub lines: bool,
}

const fn string(quote: &'static str) -> Span {
    Span {
        open: quote,
        close: quote,
        escape: Some('\\'),
        lines: false,
    }
}

/// A string whose quote is written twice to mean itself, which needs no special care:
/// it reads as two strings side by side.
const fn doubled(quote: &'static str) -> Span {
    Span {
        open: quote,
        close: quote,
        escape: None,
        lines: false,
    }
}

const fn long(open: &'static str, close: &'static str) -> Span {
    Span {
        open,
        close,
        escape: None,
        lines: true,
    }
}

const DOUBLE: Span = string("\"");
const SINGLE: Span = string("'");

/// How a language looks, as far as coloring goes.
pub(crate) struct Lexicon {
    pub line_comments: &'static [&'static str],
    pub block_comments: &'static [Span],
    /// Tried in order: longer openings first.
    pub strings: &'static [Span],
    /// Separated by spaces.
    pub keywords: &'static str,
    pub constants: &'static str,
    pub ignore_case: bool,
    /// Characters besides letters, digits and "_" that belong to words.
    pub word: &'static str,
    /// Whether a word starting with a capital letter names a type.
    pub capital_types: bool,
}

const BASE: Lexicon = Lexicon {
    line_comments: &[],
    block_comments: &[],
    strings: &[DOUBLE, SINGLE],
    keywords: "",
    constants: "true false null",
    ignore_case: false,
    word: "",
    capital_types: false,
};

const C_BLOCK: &[Span] = &[long("/*", "*/")];
const C_LIKE: Lexicon = Lexicon {
    line_comments: &["//"],
    block_comments: C_BLOCK,
    capital_types: true,
    ..BASE
};
const ML_BLOCK: &[Span] = &[long("(*", "*)")];

pub(crate) static ADA: Lexicon = Lexicon {
    line_comments: &["--"],
    strings: &[doubled("\"")],
    keywords: "abort abs abstract accept access aliased all and array at begin body case constant declare delay delta digits do else elsif end entry exception exit for function generic goto if in interface is limited loop mod new not of or others out overriding package pragma private procedure protected raise range record rem renames requeue return reverse select separate some subtype synchronized tagged task terminate then type until use when while with xor",
    ignore_case: true,
    ..BASE
};
pub(crate) static ASSEMBLY: Lexicon = Lexicon {
    line_comments: &[";", "#", "//"],
    block_comments: C_BLOCK,
    keywords: "section segment global globl extern public db dw dd dq resb resw resd resq equ times proc endp end include macro endm align bits org text data bss mov lea push pop call ret jmp je jne jz jnz jg jge jl jle ja jae jb jbe cmp test add sub mul imul div idiv inc dec neg and or xor not shl shr sar rol ror nop int syscall ldr str ldp stp adr adrp bl blr br cbz cbnz",
    ignore_case: true,
    word: ".%",
    ..BASE
};
pub(crate) static AWK: Lexicon = Lexicon {
    line_comments: &["#"],
    strings: &[DOUBLE],
    keywords: "BEGIN END break continue delete do else exit for function getline if in next nextfile print printf return switch case default while",
    word: "$",
    ..BASE
};
pub(crate) static COBOL: Lexicon = Lexicon {
    line_comments: &["*>"],
    strings: &[doubled("\""), doubled("'")],
    keywords: "accept add alter author by call cancel close comp comp-3 compute configuration continue copy data delete display divide division else end end-evaluate end-if end-perform end-read environment evaluate exit fd file file-control file-section filler from giving go goback greater identification if initialize input input-output inspect into is less linkage local-storage merge move multiply not occurs of open or organization output perform pic picture procedure program program-id read record redefines remainder replacing return rewrite run search section select sequential set sort start stop string subtract than then through thru times to unstring until usage using value values varying when with working-storage write",
    constants: "zero zeros zeroes space spaces high-values low-values true false",
    ignore_case: true,
    word: "-",
    ..BASE
};
pub(crate) static COFFEESCRIPT: Lexicon = Lexicon {
    line_comments: &["#"],
    block_comments: &[long("###", "###")],
    strings: &[
        long("\"\"\"", "\"\"\""),
        long("'''", "'''"),
        DOUBLE,
        SINGLE,
        string("`"),
    ],
    keywords: "and await break by case catch class continue debugger default delete do else export extends finally for from if import in instanceof is isnt let loop new not of or return super switch then this throw try typeof unless until var when while with yield",
    constants: "true false null undefined yes no on off",
    word: "$@",
    ..BASE
};
pub(crate) static CRYSTAL: Lexicon = Lexicon {
    line_comments: &["#"],
    strings: &[DOUBLE, SINGLE, string("`")],
    keywords: "abstract alias annotation as asm begin break case class def do else elsif end ensure enum extend for fun if in include instance_sizeof is_a? lib macro module next of out pointerof private protected require rescue responds_to? return select self sizeof struct super then type typeof uninitialized union unless until verbatim when while with yield",
    constants: "true false nil",
    word: "?!@",
    capital_types: true,
    ..BASE
};
pub(crate) static D: Lexicon = Lexicon {
    block_comments: &[long("/*", "*/"), long("/+", "+/")],
    strings: &[DOUBLE, SINGLE, long("`", "`")],
    keywords: "abstract alias align asm assert auto body bool break byte case cast catch char class const continue dchar debug default delegate deprecated do double else enum export extern final finally float for foreach foreach_reverse function goto if immutable import in inout int interface invariant is lazy long mixin module new nothrow out override package pragma private protected public pure real ref return scope shared short static struct super switch synchronized template this throw try typeof ubyte uint ulong union unittest ushort version void wchar while with",
    ..C_LIKE
};
pub(crate) static ELM: Lexicon = Lexicon {
    line_comments: &["--"],
    block_comments: &[long("{-", "-}")],
    strings: &[long("\"\"\"", "\"\"\""), DOUBLE, SINGLE],
    keywords: "alias as case else exposing if import in infix let module of port then type where",
    constants: "True False",
    capital_types: true,
    ..BASE
};
pub(crate) static FORTRAN: Lexicon = Lexicon {
    line_comments: &["!"],
    strings: &[doubled("\""), doubled("'")],
    keywords: "allocatable allocate associate block call case character class close common complex contains continue cycle data deallocate default dimension do double elemental else elseif end enddo endif endfunction endmodule endprogram endsubroutine entry enum equivalence exit external final forall format function generic goto if implicit import in include inout inquire integer intent interface intrinsic kind len logical module namelist none nullify only open operator optional out parameter pointer precision print private procedure program protected public pure read real recursive result return save select sequence stop subroutine target then type use value volatile where while write",
    constants: ".true. .false.",
    ignore_case: true,
    word: ".",
    ..BASE
};
pub(crate) static FSHARP: Lexicon = Lexicon {
    line_comments: &["//"],
    block_comments: ML_BLOCK,
    strings: &[long("\"\"\"", "\"\"\""), long("@\"", "\""), DOUBLE],
    keywords: "abstract and as assert base begin class default delegate do done downcast downto elif else end exception extern finally fixed for fun function global if in inherit inline interface internal lazy let match member module mutable namespace new not of open or override private public rec return select sig static struct then to try type upcast use val void when while with yield async task",
    constants: "true false null",
    capital_types: true,
    ..BASE
};
pub(crate) static GLEAM: Lexicon = Lexicon {
    line_comments: &["//"],
    strings: &[Span {
        lines: true,
        ..DOUBLE
    }],
    keywords: "as assert auto case const delegate derive echo else fn if implement import let macro opaque panic pub test todo type use",
    constants: "True False Nil",
    capital_types: true,
    ..BASE
};
pub(crate) static JULIA: Lexicon = Lexicon {
    line_comments: &["#"],
    block_comments: &[long("#=", "=#")],
    strings: &[long("\"\"\"", "\"\"\""), DOUBLE],
    keywords: "abstract baremodule begin break catch const continue do else elseif end export finally for function global if import in isa let local macro module mutable outer primitive public quote return struct try type using where while",
    constants: "true false nothing missing NaN Inf pi",
    word: "!@",
    capital_types: true,
    ..BASE
};
pub(crate) static LATEX: Lexicon = Lexicon {
    line_comments: &["%"],
    strings: &[],
    keywords: "\\begin \\end \\documentclass \\usepackage \\newcommand \\renewcommand \\section \\subsection \\subsubsection \\chapter \\part \\paragraph \\title \\author \\date \\maketitle \\label \\ref \\cite \\include \\input \\item \\textbf \\textit \\emph \\frac \\sum \\int",
    constants: "",
    word: "\\",
    ..BASE
};
pub(crate) static LISP: Lexicon = Lexicon {
    line_comments: &[";"],
    block_comments: &[long("#|", "|#")],
    strings: &[Span {
        lines: true,
        ..DOUBLE
    }],
    keywords: "and begin case cond define define-record-type define-syntax defclass defconst defconstant defcustom defgeneric defmacro defmethod defpackage defparameter defstruct defun defvar delay do dolist dotimes else flet for if in-package labels lambda let let* letrec loop match module or prog1 progn provide quasiquote quote require set! setf setq struct syntax-rules unless unquote unwind-protect use-package when while with-open-file",
    constants: "nil t #t #f",
    word: "-!?*<>=/+:#",
    ..BASE
};
pub(crate) static MATLAB: Lexicon = Lexicon {
    line_comments: &["%"],
    block_comments: &[long("%{", "%}")],
    strings: &[doubled("\"")],
    keywords: "break case catch classdef continue else elseif end enumeration events for function global if methods otherwise parfor persistent properties return spmd switch try while",
    constants: "true false pi inf nan eps",
    ..BASE
};
pub(crate) static NIM: Lexicon = Lexicon {
    line_comments: &["#"],
    block_comments: &[long("#[", "]#")],
    strings: &[long("\"\"\"", "\"\"\""), DOUBLE, SINGLE],
    keywords: "addr and as asm bind block break case cast concept const continue converter defer discard distinct div do elif else end enum except export finally for from func if import in include interface is isnot iterator let macro method mixin mod not notin object of or out proc ptr raise ref return shl shr static template try tuple type using var when while xor yield",
    constants: "true false nil",
    capital_types: true,
    ..BASE
};
pub(crate) static OBJECTIVE_C: Lexicon = Lexicon {
    keywords: "@autoreleasepool @catch @class @dynamic @end @finally @implementation @import @interface @optional @property @protocol @required @selector @synchronized @synthesize @throw @try #define #elif #else #endif #if #ifdef #ifndef #import #include #pragma #undef atomic auto assign bool break case char const continue copy default do double else enum extern float for goto id if in inline instancetype int long nonatomic nonnull nullable readonly readwrite register retain return self short signed sizeof static strong struct super switch typedef typeof union unsigned void volatile weak while __block __weak __strong",
    constants: "YES NO nil Nil NULL true false",
    word: "@#",
    ..C_LIKE
};
pub(crate) static OCAML: Lexicon = Lexicon {
    block_comments: ML_BLOCK,
    // A lone ' is part of names and type variables.
    strings: &[
        Span {
            lines: true,
            ..DOUBLE
        },
        long("{|", "|}"),
    ],
    keywords: "and as assert asr begin class constraint do done downto else end exception external for fun function functor if in include inherit initializer land lazy let lor lsl lsr lxor match method mod module mutable new nonrec object of open or private rec sig struct then to try type val virtual when while with",
    constants: "true false",
    word: "'",
    capital_types: true,
    ..BASE
};
pub(crate) static ODIN: Lexicon = Lexicon {
    strings: &[DOUBLE, SINGLE, long("`", "`")],
    keywords: "asm auto_cast bit_field bit_set break case cast context continue defer distinct do dynamic else enum fallthrough for foreign if import in map matrix not_in or_break or_continue or_else or_return package proc return struct switch transmute typeid union using when where int uint i8 i16 i32 i64 u8 u16 u32 u64 f16 f32 f64 bool string rune rawptr any",
    constants: "true false nil",
    ..C_LIKE
};
pub(crate) static PASCAL: Lexicon = Lexicon {
    line_comments: &["//"],
    block_comments: &[long("(*", "*)"), long("{", "}")],
    strings: &[doubled("'")],
    keywords: "and array as asm begin case class const constructor destructor div do downto else end except exports file finalization finally for function goto if implementation in inherited initialization inline interface is label library mod not object of on operator or out overload override packed private procedure program property protected public published raise record repeat set shl shr string then threadvar to try type unit until uses var virtual while with xor integer boolean char real double byte word",
    constants: "true false nil",
    ignore_case: true,
    ..BASE
};
pub(crate) static PERL: Lexicon = Lexicon {
    line_comments: &["#"],
    block_comments: &[long("=pod", "=cut"), long("=head", "=cut")],
    strings: &[
        Span {
            lines: true,
            ..DOUBLE
        },
        Span {
            lines: true,
            ..SINGLE
        },
        string("`"),
    ],
    keywords: "BEGIN END and bless chomp chop close cmp continue defined delete die do each else elsif eq eval exists exit for foreach ge given goto grep gt if join keys last le local lt map my ne next no not open or our package pop print printf push redo ref require return reverse say scalar shift sort splice split sprintf sub substr undef unless unshift until use values wantarray warn when while xor",
    constants: "__FILE__ __LINE__ __PACKAGE__ __END__ __DATA__",
    word: "$@%",
    ..BASE
};
pub(crate) static PRISMA: Lexicon = Lexicon {
    keywords: "datasource generator model enum type view",
    ..C_LIKE
};
pub(crate) static PUG: Lexicon = Lexicon {
    line_comments: &["//"],
    keywords: "append block case default doctype each else extends for if in include mixin prepend unless when while",
    word: "-",
    ..BASE
};
pub(crate) static REASON: Lexicon = Lexicon {
    keywords: "and as assert async await catch constraint else exception external for if in include lazy let module mutable of open private rec switch to try type when while",
    ..C_LIKE
};
pub(crate) static RESTRUCTURED_TEXT: Lexicon = Lexicon {
    line_comments: &[".. "],
    strings: &[long("``", "``"), string("`")],
    constants: "",
    ..BASE
};
pub(crate) static SHADER: Lexicon = Lexicon {
    keywords: "#define #elif #else #endif #if #ifdef #ifndef #include #pragma #version #extension attribute bool break buffer bvec2 bvec3 bvec4 case cbuffer centroid compute const continue default discard do double else enable flat float float2 float3 float4 float2x2 float3x3 float4x4 fn for fragment half half2 half3 half4 highp if in inout int int2 int3 int4 invariant isampler2D ivec2 ivec3 ivec4 layout let loop lowp mat2 mat3 mat4 mediump out override precision register return sampler sampler2D sampler3D samplerCube shared smooth static struct switch technique pass typedef uint uint2 uint3 uint4 uniform usampler2D uvec2 uvec3 uvec4 var varying vec2 vec3 vec4 vec2f vec3f vec4f vertex void while workgroup f16 f32 i32 u32 array ptr storage read write",
    word: "#",
    ..C_LIKE
};
pub(crate) static SOLIDITY: Lexicon = Lexicon {
    keywords: "abstract address anonymous as assembly bool break bytes bytes4 bytes20 bytes32 calldata case catch constant constructor continue contract default delete do else emit enum error event external fallback final for function if immutable import indexed int int256 interface internal is let library mapping memory modifier new override payable pragma private public pure receive return returns revert solidity storage string struct super switch this throw try type uint uint8 uint128 uint256 unchecked using var view virtual while",
    constants: "true false wei gwei ether seconds minutes hours days weeks",
    ..C_LIKE
};
pub(crate) static STYLUS: Lexicon = Lexicon {
    line_comments: &["//"],
    block_comments: C_BLOCK,
    keywords: "@import @media @keyframes @extend @require @block if else unless for in return",
    word: "@-$",
    ..BASE
};
pub(crate) static TCL: Lexicon = Lexicon {
    line_comments: &["#"],
    strings: &[Span {
        lines: true,
        ..DOUBLE
    }],
    keywords: "after append array break catch close concat continue default dict else elseif error eval exit expr file for foreach format gets global if incr info join lappend lindex list llength lrange lreplace lsearch lsort namespace open package proc puts read regexp regsub rename return scan set source split string switch then throw try unset uplevel upvar variable while",
    word: "$:",
    ..BASE
};
pub(crate) static TYPST: Lexicon = Lexicon {
    keywords: "#and #as #break #context #continue #else #for #if #import #in #include #let #not #or #return #set #show #while let set show import include if else for in while return context",
    constants: "none auto true false",
    word: "#-",
    capital_types: false,
    strings: &[DOUBLE],
    ..C_LIKE
};
pub(crate) static V: Lexicon = Lexicon {
    strings: &[DOUBLE, SINGLE, string("`")],
    keywords: "as asm assert atomic break const continue defer else enum fn for go goto if import in interface is isreftype lock match module mut or pub return rlock select shared sizeof spawn static struct type typeof union unsafe volatile bool string i8 i16 int i64 u8 u16 u32 u64 f32 f64 rune voidptr",
    constants: "true false none",
    ..C_LIKE
};
pub(crate) static VERILOG: Lexicon = Lexicon {
    strings: &[DOUBLE],
    keywords: "always always_comb always_ff always_latch and assert assign automatic begin bit break buf byte case casex casez class clocking const constraint continue cover covergroup default defparam disable do else end endcase endclass endfunction endgenerate endinterface endmodule endpackage endproperty endsequence endtask enum event extends extern final for force foreach forever fork function generate genvar if iff implements import initial inout input inside int integer interface join localparam logic longint modport module nand negedge new nor not or output package packed parameter posedge primitive priority program property pure rand real reg repeat return sequence shortint signed static string struct super supply0 supply1 task this time timescale tri typedef union unique unsigned var virtual void wait while wire with xnor xor `define `endif `else `ifdef `ifndef `include `timescale",
    constants: "null",
    word: "$`",
    capital_types: false,
    ..C_LIKE
};
pub(crate) static VHDL: Lexicon = Lexicon {
    line_comments: &["--"],
    block_comments: C_BLOCK,
    strings: &[doubled("\"")],
    keywords: "abs access after alias all and architecture array assert attribute begin block body buffer bus case component configuration constant disconnect downto else elsif end entity exit file for function generate generic group guarded if impure in inertial inout is label library linkage literal loop map mod nand new next nor not null of on open or others out package port postponed procedure process pure range record register reject rem report return rol ror select severity shared signal sla sll sra srl subtype then to transport type unaffected units until use variable wait when while with xnor xor std_logic std_logic_vector integer boolean",
    constants: "true false",
    ignore_case: true,
    ..BASE
};
pub(crate) static VIM: Lexicon = Lexicon {
    line_comments: &["\" ", "# "],
    strings: &[DOUBLE, doubled("'")],
    keywords: "augroup autocmd break call catch command continue def echo echom else elseif endclass enddef endfor endfunction endif endtry endwhile execute export final finally finish for function highlight if import in inoremap let map nmap nnoremap noremap normal return set setlocal silent source syntax throw try unlet var vim9script vmap vnoremap while",
    word: "!:#",
    ..BASE
};
pub(crate) static VISUAL_BASIC: Lexicon = Lexicon {
    line_comments: &["'", "REM "],
    strings: &[doubled("\"")],
    keywords: "addhandler addressof alias and andalso as async await boolean byref byte byval call case catch cbool cdate cdbl char cint class const continue cstr ctype date decimal declare default delegate dim directcast do double each else elseif end enum erase error event exit finally for friend function get gettype global goto handles if implements imports in inherits integer interface is isnot let lib like long loop me mod module mustinherit mustoverride mybase namespace new next not object of on option optional or orelse out overloads overridable overrides paramarray partial preserve private property protected public raiseevent readonly redim removehandler resume return sbyte select set shadows shared short single static step stop string structure sub synclock then throw to try trycast typeof uinteger until using when while with withevents writeonly xor yield",
    constants: "true false nothing",
    ignore_case: true,
    ..BASE
};

/// A lexicon ready to scan with.
pub(crate) struct Lexer {
    lexicon: &'static Lexicon,
    keywords: HashSet<&'static str>,
    constants: HashSet<&'static str>,
}

/// What is open at the start of a line: 0 for nothing, else one more than the index of
/// a block comment, or of a string after those.
type Open = u8;

/// What each line starts in. The first line starts in nothing.
#[derive(Default)]
pub(crate) struct LineStates(RefCell<States>);

/// `starts[..known]` are certain. After an edit, those below the changed lines are what
/// they were before it: once the scan finds a line below the edit starting as it did, the
/// rest is the same too, and is not scanned again. So typing at the top of a long file
/// shown also near its end scans a few lines, not the file.
#[derive(Default)]
struct States {
    starts: Vec<Open>,
    known: usize,
    /// The last changed line: a match after it proves the rest.
    changed_to: usize,
}

/// A line whose start is not known (one the edit made): never what a scan finds.
const UNKNOWN: Open = Open::MAX;

impl LineStates {
    /// What the lines after `line` start in is not known, nor guessed: the text may be
    /// another one altogether.
    pub(crate) fn changed_at(&self, line: usize) {
        let mut states = self.0.borrow_mut();
        let keep = (line + 1).min(states.known);
        states.starts.truncate(keep);
        states.known = keep;
    }

    /// Lines `start..=old_end` became `start..=new_end`. The starts below them move along,
    /// kept to be confirmed. With an earlier edit not confirmed yet, they are dropped.
    pub(crate) fn changed(&self, start: usize, old_end: usize, new_end: usize) {
        let mut states = self.0.borrow_mut();
        let unconfirmed = states.known < states.starts.len();
        let States {
            starts,
            known,
            changed_to,
        } = &mut *states;
        if unconfirmed || start + 1 >= starts.len() {
            starts.truncate((start + 1).min(*known));
            *known = starts.len();
            *changed_to = new_end;
            return;
        }
        let old = (start + 1)..(old_end + 1).min(starts.len());
        starts.splice(old, std::iter::repeat_n(UNKNOWN, new_end - start));
        *known = start + 1;
        *changed_to = new_end;
    }
}

impl Lexer {
    pub(crate) fn new(lexicon: &'static Lexicon) -> Self {
        Self {
            lexicon,
            keywords: lexicon.keywords.split_whitespace().collect(),
            constants: lexicon.constants.split_whitespace().collect(),
        }
    }

    /// The spans of the lines `range` touches, with their capture index.
    pub(crate) fn highlights(
        &self,
        rope: &Rope,
        range: Range<usize>,
        states: &LineStates,
    ) -> Vec<(Range<usize>, u32)> {
        let len = rope.len_bytes();
        if len > MAX_BYTES || range.start >= range.end {
            return Vec::new();
        }
        let first = rope.byte_to_line(range.start.min(len));
        let last = rope.byte_to_line(range.end.min(len));
        let mut states = states.0.borrow_mut();
        let States {
            starts,
            known,
            changed_to,
        } = &mut *states;
        if starts.is_empty() {
            starts.push(0);
            *known = 1;
        }
        let mut text = String::new();
        let mut out = Vec::new();
        // From the last line whose start is known.
        for line in (*known - 1).min(first)..=last {
            text.clear();
            let slice = rope.line(line);
            let mut left = MAX_LINE_BYTES;
            for chunk in slice.chunks() {
                let part = &chunk[..chunk.floor_char_boundary(left)];
                text.push_str(part);
                left -= part.len();
                if part.len() < chunk.len() {
                    break;
                }
            }
            let wanted = line >= first;
            let start = rope.line_to_byte(line);
            let end = self.line(
                text.trim_end_matches('\n'),
                starts[line],
                |span, capture| {
                    if wanted {
                        out.push((start + span.start..start + span.end, capture));
                    }
                },
            );
            let next = line + 1;
            if next >= *known && line >= *changed_to && starts.get(next) == Some(&end) {
                // Below the edit, a line starts as it did: so do all after it.
                *known = starts.len();
            } else {
                match starts.get_mut(next) {
                    Some(start) => *start = end,
                    None => starts.push(end),
                }
                *known = (*known).max(next + 1);
            }
        }
        out
    }

    fn span(&self, open: Open) -> Option<(Span, u32)> {
        let index = usize::from(open).checked_sub(1)?;
        let blocks = self.lexicon.block_comments;
        match blocks.get(index) {
            Some(block) => Some((*block, COMMENT)),
            None => Some((*self.lexicon.strings.get(index - blocks.len())?, STRING)),
        }
    }

    /// Scans one line that starts in `open`; returns what the next one starts in.
    fn line(&self, text: &str, open: Open, mut found: impl FnMut(Range<usize>, u32)) -> Open {
        let mut at = 0;
        if let Some((span, capture)) = self.span(open) {
            match close(text, 0, &span) {
                Some(end) => {
                    found(0..end, capture);
                    at = end;
                }
                None => {
                    found(0..text.len(), capture);
                    return open;
                }
            }
        }
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            if c.is_whitespace() {
                at += c.len_utf8();
                continue;
            }
            // Block comments first: "#=" is not a "#" comment, nor "--[[" a "--" one.
            if let Some((index, span, capture)) = self.opening(rest) {
                match close(text, at + span.open.len(), &span) {
                    Some(end) => {
                        found(at..end, capture);
                        at = end;
                        continue;
                    }
                    None => {
                        found(at..text.len(), capture);
                        return if span.lines { index } else { 0 };
                    }
                }
            }
            if self.lexicon.line_comments.iter().any(|t| {
                rest.get(..t.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(t))
            }) {
                found(at..text.len(), COMMENT);
                return 0;
            }
            if c.is_ascii_digit() {
                let len = number_len(rest);
                found(at..at + len, NUMBER);
                at += len;
                continue;
            }
            if self.is_word(c) {
                let len = rest.find(|c| !self.is_word(c)).unwrap_or(rest.len());
                if let Some(capture) = self.word(&rest[..len], &rest[len..]) {
                    found(at..at + len, capture);
                }
                at += len;
                continue;
            }
            at += c.len_utf8();
        }
        0
    }

    /// The block comment or string `rest` starts with.
    fn opening(&self, rest: &str) -> Option<(Open, Span, u32)> {
        let blocks = self.lexicon.block_comments.iter().map(|s| (s, COMMENT));
        let strings = self.lexicon.strings.iter().map(|s| (s, STRING));
        blocks
            .chain(strings)
            .enumerate()
            .find(|(_, (span, _))| rest.starts_with(span.open))
            .map(|(i, (span, capture))| (i as Open + 1, *span, capture))
    }

    fn is_word(&self, c: char) -> bool {
        c.is_alphanumeric() || c == '_' || self.lexicon.word.contains(c)
    }

    fn word(&self, word: &str, after: &str) -> Option<u32> {
        let lower;
        let key = if self.lexicon.ignore_case {
            lower = word.to_ascii_lowercase();
            lower.as_str()
        } else {
            word
        };
        if self.keywords.contains(key) {
            Some(KEYWORD)
        } else if self.constants.contains(key) {
            Some(CONSTANT)
        } else if after.starts_with('(') {
            Some(FUNCTION)
        } else if self.lexicon.capital_types && word.starts_with(char::is_uppercase) {
            Some(TYPE)
        } else {
            None
        }
    }
}

/// Where `span`, open in `text` before `from`, ends.
fn close(text: &str, from: usize, span: &Span) -> Option<usize> {
    let mut at = from;
    while let Some(c) = text[at..].chars().next() {
        if span.escape == Some(c) {
            at += c.len_utf8();
            at += text[at..].chars().next().map_or(0, char::len_utf8);
        } else if text[at..].starts_with(span.close) {
            return Some(at + span.close.len());
        } else {
            at += c.len_utf8();
        }
    }
    None
}

/// The length of the number `text` starts with: 42, 0xFF, 1_000, 2.5e-3, 10u8.
fn number_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut at = 1;
    while let Some(&b) = bytes.get(at) {
        let digit_next = bytes.get(at + 1).is_some_and(u8::is_ascii_digit);
        let exponent = matches!(bytes[at - 1], b'e' | b'E') && !text.starts_with("0x");
        if b.is_ascii_alphanumeric()
            || b == b'_'
            || (b == b'.' && digit_next)
            || (matches!(b, b'+' | b'-') && exponent && digit_next)
        {
            at += 1;
        } else {
            break;
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(lexicon: &'static Lexicon, text: &str) -> Vec<(String, &'static str)> {
        let rope = Rope::from_str(text);
        Lexer::new(lexicon)
            .highlights(&rope, 0..text.len(), &LineStates::default())
            .into_iter()
            .map(|(r, c)| (text[r].to_string(), CAPTURES[c as usize]))
            .collect()
    }

    #[test]
    fn words_strings_and_numbers_are_told_apart() {
        let found = scan(
            &JULIA,
            "function area(r) # pi\n  \"a # \\\" b\" * 2.5e-3 #= one\ntwo =# end\n",
        );
        let expected = [
            ("function", "keyword"),
            ("area", "function"),
            ("# pi", "comment"),
            ("\"a # \\\" b\"", "string"),
            ("2.5e-3", "number"),
            ("#= one", "comment"),
            ("two =#", "comment"),
            ("end", "keyword"),
        ];
        assert_eq!(found, expected.map(|(t, c)| (t.to_string(), c)));
    }

    #[test]
    fn case_and_doubled_quotes_follow_the_language() {
        let found = scan(&PASCAL, "BEGIN x := 'it''s'; { c } END.\n");
        assert_eq!(found[0], ("BEGIN".into(), "keyword"));
        assert_eq!(found[1], ("'it'".into(), "string"));
        assert_eq!(found[2], ("'s'".into(), "string"));
        assert_eq!(found[3], ("{ c }".into(), "comment"));
        assert_eq!(scan(&OCAML, "let f' = 'a\n")[0], ("let".into(), "keyword"));
    }

    #[test]
    fn a_line_far_down_knows_what_it_starts_in_and_edits_forget_it() {
        let mut text = String::from("/* open\n");
        text.push_str(&"x\n".repeat(1000));
        let mut rope = Rope::from_str(&text);
        let lexer = Lexer::new(&SOLIDITY);
        let states = LineStates::default();
        let end = rope.len_bytes();
        let last = lexer.highlights(&rope, end - 2..end - 1, &states);
        assert_eq!(last, [(end - 2..end - 1, COMMENT)]);
        // The comment is closed on its first line: nothing below is one any more.
        rope.insert(7, "*/");
        states.changed_at(0);
        let end = rope.len_bytes();
        assert!(
            lexer
                .highlights(&rope, end - 2..end - 1, &states)
                .is_empty()
        );
    }

    /// An edit near the top, with lines shown near the end: once a line below the edit
    /// starts as before, the rest is not scanned again, and what an edit does change below
    /// it still shows.
    #[test]
    fn lines_below_an_edit_are_confirmed_not_scanned_again() {
        let lexer = Lexer::new(&SOLIDITY);
        let mut rope = Rope::from_str(&format!("a\n{}/* c */\n", "x\n".repeat(5000)));
        let states = LineStates::default();
        let end = rope.len_bytes();
        let tail = end - 8..end - 1;
        assert_eq!(
            lexer.highlights(&rope, tail.clone(), &states),
            [(tail.clone(), COMMENT)]
        );
        // A new line at the top: lines move down by one, and are confirmed at once.
        rope.insert(1, "\nb");
        states.changed(0, 0, 1);
        lexer.highlights(&rope, 0..4, &states);
        assert_eq!(states.0.borrow().known, states.0.borrow().starts.len());
        let end = rope.len_bytes();
        let tail = end - 8..end - 1;
        assert_eq!(
            lexer.highlights(&rope, tail.clone(), &states),
            [(tail, COMMENT)]
        );
        // An edit that does change what is below: an open comment at the top.
        rope.insert(0, "/*");
        states.changed(0, 0, 0);
        lexer.highlights(&rope, 0..4, &states);
        assert!(states.0.borrow().known < states.0.borrow().starts.len());
        let end = rope.len_bytes();
        let last_x = rope.line_to_byte(5001);
        assert_eq!(
            lexer.highlights(&rope, last_x..last_x + 1, &states),
            [(last_x..last_x + 1, COMMENT)]
        );
        assert!(end > last_x);
        // Lines removed: `x` lines 2..=4 joined into line 2.
        let from = rope.line_to_byte(2);
        let to = rope.line_to_byte(5);
        rope.remove(rope.byte_to_char(from)..rope.byte_to_char(to));
        states.changed(2, 5, 2);
        let fresh = LineStates::default();
        let end = rope.len_bytes();
        assert_eq!(
            lexer.highlights(&rope, 0..end, &states),
            lexer.highlights(&rope, 0..end, &fresh)
        );
    }

    #[test]
    fn two_views_see_a_comment_opened_far_above() {
        let lexer = Lexer::new(&PASCAL);
        let mut text = String::from("program Test;\n{ a comment }\nbegin\n");
        for i in 0..3000 {
            text.push_str(&format!("  x := {i}; // line\n"));
        }
        text.push_str("{ last comment }\nend.\n");
        let mut rope = Rope::from_str(&text);
        let states = LineStates::default();
        let top = |rope: &Rope| 0..rope.line_to_byte(40);
        let tail = |rope: &Rope| rope.line_to_byte(2980)..rope.line_to_byte(3003);
        lexer.highlights(&rope, top(&rope), &states);
        lexer.highlights(&rope, tail(&rope), &states);
        let at = rope.line_to_byte(3) + 2;
        rope.insert(rope.byte_to_char(at), "{");
        states.changed(3, 3, 3);
        lexer.highlights(&rope, top(&rope), &states);
        let spans = lexer.highlights(&rope, tail(&rope), &states);
        let fresh = lexer.highlights(&rope, tail(&rope), &LineStates::default());
        assert_eq!(spans, fresh);
        assert!(
            spans.iter().all(|(_, c)| *c == COMMENT),
            "{:?}",
            &spans[..3]
        );
    }

    #[test]
    fn odd_text_is_scanned_without_panics() {
        let odd = "\u{1F600}'é\\\n\"\\é\u{1F600}\n1e+ 0x.. 1_\n#=\u{301}\n\\";
        for lexicon in [
            &JULIA,
            &PERL,
            &LISP,
            &LATEX,
            &VISUAL_BASIC,
            &COBOL,
            &RESTRUCTURED_TEXT,
        ] {
            scan(lexicon, odd);
        }
        let long = format!("\"{}\" x\n", "é".repeat(MAX_LINE_BYTES));
        scan(&SOLIDITY, &long);
        assert!(scan(&SOLIDITY, "").is_empty());
    }
}
