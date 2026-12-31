
use std::arch::x86_64::_pext_u64;
use std::convert::Infallible;
use std::hash::Hash;
use std::hint::{black_box, unreachable_unchecked};
use std::mem::{transmute, transmute_copy};
use std::num::{NonZero, NonZeroU128, NonZeroU64};
use std::ptr;
use std::ptr::{dangling, slice_from_raw_parts, NonNull};
use std::rc::Rc;
use std::time::Instant;
use crate::util::{ConstVec, Helper};
//TODO better approach than nested vec


#[repr(u8)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum Analyzer{
    Warning(&'static str),
    Error(&'static str),
}

pub struct Lexer {
    //no keyword is longer than 8 that's why 8 static array len thing
    keywords: [ConstVec<Keyword, 8>; 8],
    primitive_types: ConstVec<Type, 8>,

    //this is needed for string handling and replacing the expr for the "normal" one
    //i'd like it to be Box<str> but to make the lexer const callable we need to introduce a lifetime
    //or do a static variable somewhere... don't tempt me!
    //though... the string should already life long enough so a raw pointer might also be fine
    //Rc<str> would also be cool but not const...
    pre_normalized_line: NonNull<u8>
}

#[repr(C)]
struct Identifier{
    hash: u32,
    mutable: bool,
    ty: u8,
    flags: u8,
    _pad: u8,
    original: &'static str,
}

pub(crate) type Stream<'a> = &'a[u8];
pub(crate) type StreamChunk = [u8; 8];


//this might be useful for error reporting later as you dont have to store it in the keyword struct
static KW_NAMES: [&'static str; 1] = [""];

//I decided against storing the raw_name for the given hash inside the struct
//the extra 8 bytes are a pretty big performance cost
#[derive(Copy, Clone, Debug)]
#[repr(transparent)]
pub(crate) struct Keyword{
    pub(crate) hash: u64,
}

#[derive(Copy, Clone, Debug)]
#[repr(transparent)]
pub(crate) struct Type{
    pub(crate) hash: u64,
}

//unions being useful for once
pub(crate) union BuiltinData{
    pub(crate) kw: Keyword,
    pub(crate) ty: Type,
}


impl BuiltinData{
    pub const fn make(s: &str) -> BuiltinData{
        //TODO probably use same padding for both so i can use Helper::kw_len
        //32 for easy ascii stripping
        let mut kw = [32u8; 8];
        //64 easier for masking
        let mut bytes = [64u8; 8];

        let raw_s = s.as_bytes();
        let mut counter = 0usize;
        while counter < s.len() {
            bytes[counter] = raw_s[counter];
            kw[counter] = raw_s[counter];
            counter += 1;
        }

        //See super safe, I knew it was sound but just so I don't accidentally break it down the line
        assert!(size_of::<BuiltinData>() == size_of::<Keyword>());
        assert!(align_of::<BuiltinData>() == align_of::<Keyword>());

        assert!(size_of::<BuiltinData>() == size_of::<Type>());
        assert!(align_of::<BuiltinData>() == align_of::<Type>());
        //Also make it to LE bytes before so no BE dude breaks it
        return unsafe {transmute(u64::from_le_bytes(bytes))};
    }

    pub const fn to_u64(self) -> u64 {
        //this direction is safe as the fields are repr transparent
        unsafe{transmute(self)}
    }

    //ensure validity of the source
    pub const unsafe fn from_u64(src: u64) -> BuiltinData{ transmute(src) }
}

impl<'a> Lexer {
    pub const fn new() -> Lexer {
        //the unsafe just for accessing the union but since i just created the data its fine
        unsafe {
            return Lexer {
                //the reason this is not a static array and instead a growable vec is-
                //im thinking about being able to "overwrite" and define custom keywords at compile-time and or runtime
                //which requires being apple to append keywords as long as they are less than 8 chars long
                //They cant be empty otherwise the returned pointer wont actually have an address
                keywords: [
                    //0 case, reserved to not handle awkward indexing
                    ConstVec::from_const_array([]),
                    //1 len, probably unused
                    ConstVec::from_const_array([]),
                    //2 len
                    ConstVec::from_const_array([
                        BuiltinData::make("in").kw, //01101111
                        BuiltinData::make("or").kw, //01101001
                    ]),
                    //3 len
                    ConstVec::from_const_array([
                        BuiltinData::make("end").kw,
                        BuiltinData::make("dyn").kw,
                        BuiltinData::make("try").kw,
                        BuiltinData::make("for").kw,
                        BuiltinData::make("and").kw,
                        BuiltinData::make("not").kw,
                    ]),
                    //4 len
                    ConstVec::from_const_array([
                        BuiltinData::make("task").kw,
                        BuiltinData::make("func").kw,
                        BuiltinData::make("weak").kw,
                        BuiltinData::make("wait").kw
                    ]),
                    //5 len
                    ConstVec::from_const_array([
                        BuiltinData::make("local").kw,
                        BuiltinData::make("block").kw,
                        BuiltinData::make("while").kw,
                    ]),
                    //6 len
                    ConstVec::from_const_array([
                        BuiltinData::make("struct").kw,
                        BuiltinData::make("global").kw,
                        BuiltinData::make("strong").kw,
                        BuiltinData::make("return").kw,
                    ]),
                    //7 len
                    ConstVec::from_const_array([])
                ],

                //The star symbol for a pointer is implicitly a primitive type
                //its just not listed
                primitive_types: ConstVec::from_const_array([
                    //The stars literally aligned for this layout to work
                    //the comments signify the lowest 3 bits in the ascii rep
                    //All are 64 bits
                    //TODO maybe expand to 4 bits so i can include something like Nil or None
                    //8 raw bytes, unknown type
                    BuiltinData::make("Pack").ty,
                    BuiltinData::make("Int").ty,
                    BuiltinData::make("Bool").ty,
                    BuiltinData::make("String").ty,
                    BuiltinData::make("Tuple").ty,
                    BuiltinData::make("Uint").ty,
                    BuiltinData::make("Float").ty,
                    BuiltinData::make("?").ty
                ]),

                pre_normalized_line: NonNull::dangling(),
            }
        }
    }


    //produces the textual IR which no one wants to read lol
    pub fn try_lex_single(&mut self, line: &'a str) -> [u8; 16] {
        if line.is_empty(){
            //well we can just ignore empty lies
            return [0; 16];
        }

        let raw_lines: Stream = line.as_bytes();

        //We never mutate through this, string saving, also cant be Null because it came from a reference
        //so the new_unchecked is fine
        //the pointer stays valid for at least the function
        self.pre_normalized_line = unsafe { NonNull::new_unchecked(raw_lines.as_ptr() as *mut _) };

        //Check every line for non ascii
        assert!(Helper::non_naive_is_ascii(raw_lines), "Only ascii is allowed outside of UTF8 marked strings");

        //this function is somewhat expensive and optional
        //this function does not drop the values
        #[cfg(feature = "loose_typing")]
        let raw_lines = Helper::normalization_single::<' '>(raw_lines);

        println!("normalized: {:?}", str::from_utf8(raw_lines));

        //after this unchecked conversions should be fine

        let emptied: StreamChunk = [0u8; 8];

        let kw = Helper::load8_extend(raw_lines);

        let maybe_kw = Helper::slice8_split_and_extend_with_at_sign::<' '>(kw);

        let x = match &maybe_kw {
            //I don't want to do it like this but rust seems a bit stupid with its const matching
            declaration @ (b"local@@@" | b"global@@" | b"const@@@") => {

                unsafe {
                    let stripped_pos = Helper::kw_len(u64::from_le_bytes(*declaration));

                    let new = Helper::add_u8_slice_offset(raw_lines, stripped_pos + 1);

                    let res = self.parse_declaration(new);
                }

            },
            b"func@@@@" => {

            }
            _ => {

                //println!("unrecognized keyword: {:?}", first);
                return unsafe{transmute_copy(&[emptied, emptied])}
            }
        };

        //im not using the return value any time soon nor am i constructing it,
        //its just so the code compiles
        return unsafe {transmute_copy(&[emptied, emptied])}
    }

    pub(crate) fn parse_declaration(&mut self, stream: Stream){
        let ident = self.parse_ident(stream);
        //the normalizing function is really expensive
        //Check if there are at least 2 spaces in a row
        //TODO dirty check i know but i cant think of anything better right now
        if !Helper::check_validity(stream, ident.len(), ident.len() + 1){
            self.emit_error(Analyzer::Error("uhm"));
            panic!()
        };

        //which is the format i want
        //the new offset is + 2 due to the colon being skipped and the mandatory space
        let ident_offset_stream = unsafe {Helper::add_u8_slice_offset(stream, ident.len() + 2)};

        let ty = self.parse_type(ident_offset_stream);


        let val_offset_stream = unsafe {
            //+ 3 because ..." = val", we dont need the rest
            //i could make the spacing optional with around 5 instructions
            //so you can write "x: Int=1" but i currently don't deem it worth it
             Helper::add_u8_slice_offset(ident_offset_stream, Self::type_length(ty) + 3)
         };

        let val = black_box(self.parse_expr(ty, val_offset_stream));
        //not currently used
        black_box(val);

    }
    #[inline]
    pub(crate) const fn type_length(ty: u8) -> usize{
        //Technically the lowest 3 bits
        match ty {
            b'?' => 1, //?
            b'B' => 3, //Int
            b'G' => 5, //Float
            b'A' => 4, //Pack
            b'C' => 4, //Bool
            b'D' => 6, //String
            b'E' => 5, //Tuple
            b'F' => 4, //Uint
            _ => unreachable!(),
        }
    }

    fn parse_ident(&mut self, kw: Stream) -> &str{

        let (stream, ident, pos) = Helper::advance_stream8_get_idx::<':'>(kw, 0);
        if let Some(p) = pos{
            //Fast path
            //Quick dirty check, better error handling later
            assert!(!self.check_keyword(ident, p.get() - 1));
            self.emit_error(Analyzer::Error("Use of keyword in identifier"));

            unsafe {
                return str::from_utf8_unchecked(&*slice_from_raw_parts(stream.as_ptr(), p.get() - 1));
            }
        }

        return self.parse_ident_long(stream);

    }

    const fn parse_ident_long(&mut self, kw: Stream) -> &str{
        //Hand unrolled, not pretty i know
        let mut keyword_len = 0usize;

        //first
        let (_, _, pos) = Helper::advance_stream8_get_idx::<':'>(kw, 0);
        if let Some(x) = pos{
            keyword_len += (x.get() - 1);
            return unsafe {
                str::from_utf8_unchecked(&*slice_from_raw_parts(kw.as_ptr(), keyword_len))
            }
        }
        //Nothing found so inc by 8
        keyword_len += 8;
        //second
        let (_, _, pos) = Helper::advance_stream8_get_idx::<':'>(kw, 8);
        if let Some(x) = pos{
            keyword_len += (x.get() - 1);
            return unsafe {
                str::from_utf8_unchecked(&*slice_from_raw_parts(kw.as_ptr(), keyword_len))
            }
        }

        keyword_len += 8;

        self.emit_warning(Analyzer::Warning("Identifier length too long"));
        //third
        let (_, _, pos) = Helper::advance_stream8_get_idx::<':'>(kw, 16);
        if let Some(x) = pos{
            keyword_len += (x.get() - 1);
            return unsafe {
                str::from_utf8_unchecked(&*slice_from_raw_parts(kw.as_ptr(), keyword_len))
            }
        }
        keyword_len += 8;

        self.emit_warning(Analyzer::Warning("Identifier length too long"));

        //fourth
        let (_, _, pos) = Helper::advance_stream8_get_idx::<':'>(kw, 24);
        if let Some(x) = pos{
            keyword_len += (x.get() - 1);
            return unsafe {
                str::from_utf8_unchecked(&*slice_from_raw_parts(kw.as_ptr(), keyword_len))
            }
        }

        self.emit_error(Analyzer::Error("idk too long ident something something"));
        panic!("identifier length too long");
    }



    #[inline]
    pub(crate) const fn parse_type(&mut self, ty_stream: Stream) -> u8{
        let ty = Helper::slice8_split_and_extend_with_at_sign::<' '>(Helper::load8_extend(ty_stream));
        //The returned types directly return the correct representation for the IR
        if self.check_primitive(ty).is_some(){
            //No need to conver to u64, i only need to check the first byte anyway
            return ((ty[0] & 0x7) + b'A');
        }
        //The type is not known yet
        return '?' as u8;
    }

    pub(crate) fn parse_expr(&mut self, ty: u8, expr_stream: Stream<'a>) -> Stream<'a>{
        return expr_stream;
    }

    //Im such a clever cookie
    #[inline]
    const fn check_primitive(&mut self, maybe_type: [u8; 8]) -> Option<NonZeroU64>{
        let orig = u64::from_le_bytes(maybe_type);
        //im only matching the last 3 bits
        let try_match = orig & 0x7;
        //index will never be greater than 7 so the unchecked index is fine
        //also the primitives are statically known so this SHOULDNT be wrong, right???
        let maybe_type = unsafe {self.primitive_types.get_unchecked(try_match as usize)};

        let is_match = (orig == maybe_type.hash) as u64;

        return unsafe {
            //Keyword struct has proper alignment
            let ty: u64 = transmute(*maybe_type);
            //this is probably faster than the mul by 0 or 1
            NonZeroU64::new(ty & 0u64.wrapping_sub(is_match))
        }
    }
    #[inline]
    fn check_keyword(&mut self, maybe_kw: StreamChunk, pos: usize) -> bool{
        let trimmed_raw = Helper::slice8shorten_at_n_extend_with_char::<'@'>(maybe_kw, pos);
        return self.kw_hash(trimmed_raw, pos).is_some();
    }

    //Don't know what to do with these errors and warnings yet
    #[inline]
    const fn emit_warning(&mut self, warning: Analyzer){}
    #[inline]
    pub(crate) const fn emit_error(&mut self, error: Analyzer){}

    //i don't know if this is as fast as i want it, once i have thought of all the keywords
    //i can try making some static hash or constant
    pub const fn kw_hash(&self, of: StreamChunk, len: usize) -> Option<u64> {
        //TODO fix proper hashing
        let raw = u64::from_le_bytes(of);
        let mod_len = len & 7;

        //These masks have the bits set in the position of the
        //ascii lowest 5 bits value, e.g 'i' is "01101001" the lowest 5 bits are "01001" which is 9
        //thus the mask[mod_len] has a bit set at 9
        const LOOKUP: [u64; 8] = [
            0,
            0,
            0x00008200, //000000001000001000000000
            0x00104072, //000100000100000001110010
            0x00084202, //000010000100001000000010
            0x00801004, //100000000001000000000100
            0x0004400A, //000001000100000000001010
            0,
        ];

        //BuiltinData::make("in").kw, //01101111
        //BuiltinData::make("or").kw, //01101001
        //01111 = o

        //Extract the lowest 5 bits, they are the only relevant things
        //this can result in any index within that range
        let raw_hash = raw & 31;
        let bit = 1u64 << raw_hash;

        //Branchless version is slower
        if LOOKUP[mod_len] & bit == 0 {
            return None;
        }else {
            let index = (LOOKUP[mod_len] & (bit - 1)).count_ones() as usize;
            return unsafe {
                //the length is len & 7 so, as the keyword struct is
                Some(self.keywords[mod_len].get_unchecked(index).hash)
            }
        }
    }

}