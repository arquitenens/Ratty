
use std::intrinsics::{transmute, transmute_unchecked};
use std::mem::{transmute_copy, ManuallyDrop, MaybeUninit};
use std::num::{NonZero, NonZeroU64};
use std::{mem, ptr};
use std::arch::x86_64::_pext_u64;
use std::hint::spin_loop;
use std::intrinsics::AtomicOrdering::Relaxed;
use std::ptr::slice_from_raw_parts;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;
use crate::lexer::{Lexer, Stream, StreamChunk};


//A helper struct because I couldn't find or bothered to find crate that has both const initialization
//and const indexing/manipulation
#[derive(Debug)]
pub(crate) struct ConstVec<T, const N: usize> {
    inner: [MaybeUninit<T>; N],
    len: usize,
}
impl<T, const N: usize> ConstVec<T, N> {
    pub(crate) const fn from_const_array<const M: usize>(inner: [T; M]) -> Self where T: Sized {
        //just copied this from heapless::Vec, though its also quite straightforward and not many other ways of doing it
        let mut emptied = [const {MaybeUninit::zeroed()}; N];

        let no_drop = ManuallyDrop::new(inner);

        let src_ptr: *const T  = ptr::from_ref(&no_drop).cast();

        let dst_ptr: *mut T = ptr::from_mut(&mut emptied).cast();

        unsafe {
            ptr::copy_nonoverlapping(src_ptr, dst_ptr, M);
        }

        Self { inner: emptied, len: M }
    }
    #[inline(always)]
    pub(crate) const fn push(&mut self, value: T) -> Option<()> where T: Sized {
        //Dont really want the deconstructor running for non copy types
        let mut no_drop = ManuallyDrop::new(value);

        if self.len < N {
            let src_ptr = (&raw mut no_drop).cast();
            unsafe {
                ptr::swap(&mut self.inner[self.len], src_ptr);
            }
            return Some(())
        }
        return None
    }

    #[inline(always)]
    pub(crate) const unsafe fn get_unchecked_mut(&mut self, idx: usize) -> &mut T{
        unsafe {self.inner[idx].assume_init_mut()}
    }
    #[inline(always)]
    pub(crate) const unsafe fn get_unchecked(&self, idx: usize) -> &T{
        unsafe {self.inner[idx].assume_init_ref()}
    }
    #[inline(always)]
    pub(crate) const fn get_mut(&mut self, idx: usize) -> Option<&mut T> where T: Sized{
        if idx < self.len {
            //the index only increments with value, so if the index is there then the value must also
            //be initialized
            Some(unsafe { self.inner[idx].assume_init_mut() })
        } else {
            None
        }
    }
    #[inline(always)]
    //the transmute from T is only sound if T is sized which it is implicitly but eh
    pub(crate) const fn get(&self, idx: usize) -> Option<&T> where T: Sized{
        //the previous was not sound, i was silly
        if idx < self.len {
            Some(unsafe { self.inner[idx].assume_init_ref() })
        } else {
            None
        }

    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }
}

pub(crate) struct Helper;

impl Helper{

    const CLEAR_MASKS: [u64; 9] = [
        0x0000000000000000,
        0x00000000000000FF,
        0x000000000000FFFF,
        0x0000000000FFFFFF,
        0x00000000FFFFFFFF,
        0x000000FFFFFFFFFF,
        0x0000FFFFFFFFFFFF,
        0x00FFFFFFFFFFFFFF,
        0xFFFFFFFFFFFFFFFF
    ];

    #[inline(always)]
    pub(crate) const fn raw_cmp(a: &[u8], b: &[u8]) -> bool{
        let a = u64::from_le_bytes(Self::load8_extend(a));
        let b = u64::from_le_bytes(Self::load8_extend(b));

        return a == b;
    }
    #[inline(always)]
    pub(crate) const fn is_full(src: &[u8; 8]) -> bool {
        //if index 7 is filled then logically all others must also be filled
        src[7] != b'@'
    }

    #[inline]
    pub(crate) const fn load8_extend(src: Stream) -> StreamChunk {
        let mut emptied = [64u8; 8];
        //the compiler didn't seem to catch up on that so well fast path
        //it now produces "mov rax, qword ptr [rdi]" which is great! i didn't even have to nudge it
        if src.len() >= 8{
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr(), emptied.as_mut_ptr(), 8);
                return emptied;
            }
        }
        //LLVM just chocked on the while loop for whatever reason
        //It was ruining the performance
        let len = src.len();

        //replace with raw pointer writes if the bounds checking is bad
        unsafe {
            if len > 0 { emptied[0] = src[0]; }
            if len > 1 { emptied[1] = src[1]; }
            if len > 2 { emptied[2] = src[2]; }
            if len > 3 { emptied[3] = src[3]; }
            if len > 4 { emptied[4] = src[4]; }
            if len > 5 { emptied[5] = src[5]; }
            if len > 6 { emptied[6] = src[6]; }
            if len > 7 { emptied[7] = src[7]; }
        }

        return emptied
    }

    //where N is 8 or 0 it pretty much does nothing... so its stupid to do that?
    //but putting a branch against something like that in a private function is not worth it
    #[inline(always)]
    pub(crate) const fn slice8shorten_static_zx<const N: usize>(src: StreamChunk) -> StreamChunk{
        assert!(N > 0 && N < 8,
                "N should be between 1..8, 0 and 8 just return an empty slice");
        let mask = (1u64 << ((N & 7) << 3)).wrapping_sub(1);
        (u64::from_le_bytes(src) & mask).to_le_bytes()
    }
    #[inline(always)]
    pub(crate) const fn slice8shorten_zx(src: StreamChunk, new_len: usize) -> StreamChunk{
        let mask = (1u64 << ((new_len & 7) << 3)).wrapping_sub(1);
        (u64::from_le_bytes(src) & mask).to_le_bytes()
    }

    #[inline(always)]
    pub(crate) const fn slice8shorten_at_n_extend_with_char<const C: char>(src: StreamChunk, new_len: usize) -> StreamChunk{
        let shift = (new_len & 7) << 3;

        //This might be faster?

        let clear = Self::CLEAR_MASKS[new_len & 7];
        //dynamically make new mask
        //the compiler should usually replace the mask with a constant
        let mask: u64 = Self::repeat_char_static::<C>() << shift;
        ((u64::from_le_bytes(src) & clear) | mask).to_le_bytes()
    }

    #[inline(always)]
    pub(crate) const fn slice8shorten_extend_with_at(src: StreamChunk, new_len: usize) -> StreamChunk{

        //This might be faster?


        let clear = Self::CLEAR_MASKS[new_len & 7];

        //i don't have to shift the 0x40 mask because every accepted ascii char is above 64
        //thus it will naturally have said bit set and the OR will do nothing
        //TODO the comments are wrong, numerals and '?' are not
        ((u64::from_le_bytes(src) & clear) | 0x4040404040404040).to_le_bytes()
    }

    #[inline(always)]
    pub(crate) const fn slice8_split_and_extend_at_char<const AT: char, const WITH: char>(src: StreamChunk) -> StreamChunk{
        return match Self::char_pos::<AT>(u64::from_le_bytes(src)) {
            pos @ 0..8 => Self::slice8shorten_at_n_extend_with_char::<WITH>(src, pos),
            _ => src
        }
    }

    #[inline(always)]
    //returns a slice full of '@' when the char is not contained
    pub(crate) const fn slice8_split_and_extend_with_at_sign<const AT: char>(src: StreamChunk) -> StreamChunk{
        return Self::slice8shorten_extend_with_at(src, Self::char_pos::<AT>(u64::from_le_bytes(src)))
    }

    ///This returns the indecies incremented by 1 due to 0 being the invalid case
    ///As there is no real "range types" just yet, if they get released i can switch to that
    ///So be careful, the real "Some(x)" index is x - 1
    #[inline(always)]
    pub(crate) const fn char_pos_checked<const C: char>(string: u64) -> Option<NonZero<usize>>{
        let to_find_mask: u64 = Self::repeat_byte(C as u8);
        let x: u64 = string ^ to_find_mask;
        let y: u64 = (x.overflowing_sub(0x0101010101010101).0) & !x & 0x8080808080808080;

        let pre = (y.trailing_zeros() >> 3) as usize;

        //shift the 8 to position 0
        //must be logical shift
        let is_zero = pre >> 3;
        let altered = pre + 1 - (9 * is_zero);
        //the new constructor already does what i want.
        //i want a None when the value is zero which it just does with a transmute
        NonZero::new(altered)

    }

    ///This returns index 0..8, where 8 is invalid
    #[inline(always)]
    pub(crate) const fn char_pos<const C: char>(string: u64) -> usize{
        let to_find_mask: u64 = Self::repeat_byte(C as u8);
        let x: u64 = string ^ to_find_mask;
        let y: u64 = (x.overflowing_sub(0x0101010101010101).0) & !x & 0x8080808080808080;
        let pre = (y.trailing_zeros() >> 3) as usize;
        return pre;
    }

    //it has its niche, for example with "local@@@", "const@@@", "global@@", the AT sign pattern is sequential to pad the bytes
    //that should count for every keyword using the "ConstVec::from_const_array" function with the ".kw" field specifically
    //it does not work for identifiers since padding (0x40 padding specifically) is not guaranteed
    //unless you use the Helper::slice8_split_and_extend_with_at_sign function beforehand
    #[inline(always)]
    pub(crate) const fn kw_len(input: u64) -> usize{
        const MASK: u64 = 0x4040404040404040;
        let pos = (input ^ MASK).leading_zeros() >> 3;
        return 8 - pos as usize;
    }

    #[inline(always)]
    pub(crate) const fn repeat_byte(b: u8) -> u64 { (b as u64) * 0x0101010101010101 }
    #[inline(always)]
    pub(crate) const fn repeat_char_static<const B: char>() -> u64 { u64::from_le_bytes([B as u8; 8]) }


    #[inline(always)]
    pub(crate) const unsafe fn add_u8_slice_offset(slice_in: Stream, offset: usize) -> Stream {
        let new_len = if slice_in.len() >= offset{slice_in.len() - offset} else {slice_in.len()};
        unsafe {
            let new_ptr = &*slice_from_raw_parts(
                slice_in.as_ptr().cast::<u8>().byte_add(offset),
                new_len,
            );
            return new_ptr;
        }
    }

    pub(crate) const fn advance_stream8_get_idx<const C: char>(stream: Stream<'_>, added_offset: usize) -> (Stream<'_>, StreamChunk, Option<NonZero<usize>>){
        let offset_kw_stream = unsafe {Helper::add_u8_slice_offset(stream, added_offset)};
        let ident = Helper::load8_extend(offset_kw_stream);
        let maybe_valid_pos = Helper::char_pos_checked::<C>(u64::from_le_bytes(ident));

        return (offset_kw_stream, ident, maybe_valid_pos);
    }

    //The const rust version is optimized for code size, I don't care about that
    //My target is Me, not some shitty microcontroller
    pub(crate) const fn non_naive_is_ascii(src: Stream) -> bool{
        let mut counter = 0;
        while counter < src.len() {
            let offset_stream = unsafe {Helper::add_u8_slice_offset(src, counter)};
            let bytes = u64::from_le_bytes(Helper::load8_extend(offset_stream));
            if (bytes & 0x8080808080808080) != 0 {
                return false
            }
            counter += 8;
        }
        true
    }

    //Noop with loose typing enabled
    //its used in a branch but the compiler should notice it with inlining enabled
    //TODO i absolutely hate this and i want it gone
    const NOT_SPACE: fn(Stream, at: usize) -> bool = |s: Stream, at: usize| s[at] != b' ';
    const IS_SPACE: fn(Stream, at: usize) -> bool = |s: Stream, at: usize| s[at] == b' ';
    #[inline(always)]
    pub fn check_validity(stream: Stream, not_space: usize, is_space: usize) -> bool{
        #[cfg(not(feature = "loose_typing"))]
        {
            return Self::IS_SPACE(stream, is_space) && Self::NOT_SPACE(stream, not_space);
        }
        return true;
    }

    #[inline(always)]
    pub(crate) const fn count_spaces(chunk: [u8; 8]) -> usize {
        let x = u64::from_le_bytes(chunk) ^ 0x2020202020202020;
        (x.trailing_zeros() / 8) as usize
    }

    //did this version for a leetcode problem, but it suits my interpreter quite will
    //because now silly users are allowed to use spaces between names Yay!!!! rufff ruffff ruff arfff :3333
    ///the return value is the normalized version, the usize represents up to which index the string is valid
    ///e.g if its 5 then the other 3 elements are zero
    ///Dedup would also be a good name tbh
    pub(crate) const fn normalize_once<const PAT: char>(input: [u8; 8], ended_with_pat: &mut bool) -> ([u8; 8], usize){
        //you might want to put the construction into some parent function
        //if you're planning on calling this in a loop
        //though id be surprised if the compiler didn't catch up on that
        let pattern: u64 = u64::from_le_bytes([PAT as u8; 8]);
        const HIGH: u64 = 0x8080808080808080;
        const HIGH7: u64 = 0x7F7F7F7F7F7F7F7F;

        let raw = u64::from_le_bytes(input);

        let needle: u64 = raw ^ pattern;

        //borrow friendly version - hackers delight
        let pat_pos: u64 = !(((needle & HIGH7) + HIGH7) | needle) & HIGH;

        //anything SET here means it will NOT be included after the extraction
        //dont get it confused
        let reduced: u64 = pat_pos & ((pat_pos << 8) | (*ended_with_pat as u64) << 7);
        //the chunk size is 8, thus -8 is always fine, it wouldn't be if the chunk were to be variable length
        let keep = 8 - reduced.count_ones() as usize;
        *ended_with_pat = pat_pos & 0x8000000000000000 != 0;
        //either runtime _pext_u64 or specialized const version via const_eval_select
        //no branch needed since the keep will be zero with a word being all PAT
        //the runtime version additionally uses this:
        //let keep_mask = !((mask >> 7).wrapping_mul(0xFF));" for the pext_mask
        let res = unsafe {Self::c_pext_or(raw, reduced)};
        return (res.to_le_bytes(), keep)
    }

    //Single threaded normalization, its not as fast as i'd like it to be
    //32 bytes * 100m iters roughly 1 second
    //havent really tested this for bugs yet... oops!! will be fine, you trust me right?
    pub const fn normalization_single<const PAT: char>(input: &'_ [u8]) -> &'_ [u8] {
        let (chunks, rem) = input.as_chunks::<8>();

        let flag = &mut true;

        //I need a stable memory location
        static mut BUFFER: [u8; 512] = [0; 512];

        unsafe {
            //just gonna do this
            assert!(input.len() < 512, "Your string is too long, capped at 512 right now");

            let mut cnt = 0;

            let mut idx: usize = 0;
            while idx < chunks.len() {
                let (out, offset) = Self::normalize_once::<PAT>(chunks[idx], flag);

                idx += 1;
                let dest_ptr = (&raw mut BUFFER).byte_offset(cnt as isize) as *mut u8;
                cnt += offset;
                ptr::copy_nonoverlapping(out.as_ptr(), dest_ptr, offset);
            }

            if rem.len() > 0{
                let mut padded = [0u8; 8];
                ptr::copy_nonoverlapping(rem.as_ptr(), padded.as_mut_ptr(), rem.len());

                let (out, offset) = Self::normalize_once::<PAT>(padded, flag);
                let dest_ptr = (&raw mut BUFFER).byte_offset(cnt as isize) as *mut u8;
                cnt += offset;
                ptr::copy_nonoverlapping(out.as_ptr(), dest_ptr, offset);
            }

            return std::slice::from_raw_parts(&raw const BUFFER as *const u8, cnt);
        }
    }
    //Allows making the normalize_once const for now
    //i didnt want to use nightly features, especially not unstable ones but since the pext intrinsic is not yet stable in const
    #[inline]
    pub(crate) const fn c_pext_or(input: u64, mask: u64) -> u64{
        fn runtime(input: u64, mask: u64) -> u64 {
            //This should needs to be done for the PEXT version
            //you would want to build with your native cpu flags, (in config.toml)
            //once (if) pext is stable i will merge the functions and remove the const select
            #[cfg(target_feature = "bmi2")]
            {
                let keep_mask = !((mask >> 7).wrapping_mul(0xFF));
                return unsafe { _pext_u64(input, keep_mask) };
            }

            #[cfg(not(target_feature = "bmi2"))]
            {
                comp(input, mask)
            }
        }

        const fn comp(input: u64, mask: u64) -> u64{
            //in this mask the bit marking whether a byte should be present is in the MSB position (if thats what you call it)
            //so the math is quite simple! :3
            //i was just being stupid, this took so long
            const HIGH: u64 = 0x8000000000000000;

            let mut mask_cpy = mask;

            let mut accumulator = input;

            while mask_cpy != 0 {
                let marker = HIGH >> mask_cpy.leading_zeros();

                let below = (marker >> 7) - 1;

                accumulator = (accumulator & below) | ((accumulator >> 8) & !below);

                mask_cpy ^= marker;
            }

            return accumulator;
        }
        unsafe{
            return std::intrinsics::const_eval_select(
                (input, mask),
                comp,
                runtime,
            )
        }
    }

}