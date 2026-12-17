//! Mapping from Aurora standard-library names to C ABI runtime symbols used by
//! the native LLVM backend.
//!
//! Only functions listed here are available in AOT-compiled programs. Any
//! other native call is rejected by the backend with a clear diagnostic rather
//! than silently producing a miscompiled executable.

/// Every native function supported by the AOT runtime.
pub const NATIVE_FUNCTIONS: &[(&str, &str)] = &[
    // Core
    ("clock", "av_native_clock"),
    ("alloc", "av_native_alloc"),
    ("free", "av_native_free"),
    ("len", "av_native_len"),
    ("push", "av_native_array_push"),
    ("pop", "av_native_array_pop"),
    ("assert", "av_native_assert"),
    ("assert_eq", "av_native_assert_eq"),
    ("time::now", "av_native_time_now"),
    ("time::elapsed", "av_native_clock"),
    ("time::sleep_ms", "av_native_time_sleep_ms"),
    // Math
    ("math::abs", "av_native_math_abs"),
    ("math::min", "av_native_math_min"),
    ("math::max", "av_native_math_max"),
    ("math::pow", "av_native_math_pow"),
    ("math::sqrt", "av_native_math_sqrt"),
    ("math::floor", "av_native_math_floor"),
    ("math::ceil", "av_native_math_ceil"),
    ("math::round", "av_native_math_round"),
    ("math::sin", "av_native_math_sin"),
    ("math::cos", "av_native_math_cos"),
    ("math::tan", "av_native_math_tan"),
    ("math::log", "av_native_math_log"),
    ("math::exp", "av_native_math_exp"),
    ("math::pi", "av_native_math_pi"),
    ("math::rand", "av_native_math_rand"),
    ("math::rand_int", "av_native_math_rand_int"),
    // Strings
    ("str::len", "av_native_str_len"),
    ("str::is_empty", "av_native_str_is_empty"),
    ("str::upper", "av_native_str_upper"),
    ("str::lower", "av_native_str_lower"),
    ("str::trim", "av_native_str_trim"),
    ("str::contains", "av_native_str_contains"),
    ("str::starts_with", "av_native_str_starts_with"),
    ("str::ends_with", "av_native_str_ends_with"),
    ("str::replace", "av_native_str_replace"),
    ("str::split", "av_native_str_split"),
    ("str::lines", "av_native_str_lines"),
    ("str::join", "av_native_str_join"),
    ("str::index_of", "av_native_str_index_of"),
    ("str::substring", "av_native_str_substring"),
    ("str::repeat", "av_native_str_repeat"),
    ("str::chars", "av_native_str_chars"),
    ("str::char_at", "av_native_str_char_at"),
    ("str::parse_int", "av_native_str_parse_int"),
    ("str::parse_float", "av_native_str_parse_float"),
    ("str::from", "av_native_str_from"),
    // Arrays
    ("array::new", "av_native_array_new"),
    ("array::len", "av_native_array_len"),
    ("array::push", "av_native_array_push"),
    ("array::pop", "av_native_array_pop"),
    ("array::get", "av_native_array_get"),
    ("array::set", "av_native_array_set"),
    ("array::insert", "av_native_array_insert"),
    ("array::remove", "av_native_array_remove"),
    ("array::sort", "av_native_array_sort"),
    ("array::reverse", "av_native_array_reverse"),
    ("array::slice", "av_native_array_slice"),
    ("array::contains", "av_native_array_contains"),
    ("array::index_of", "av_native_array_index_of"),
    ("array::sum", "av_native_array_sum"),
    ("array::min", "av_native_array_min"),
    ("array::max", "av_native_array_max"),
    ("array::clear", "av_native_array_clear"),
    ("array::concat", "av_native_array_concat"),
    // Bit manipulation
    ("bit::and", "av_native_bit_and"),
    ("bit::or", "av_native_bit_or"),
    ("bit::xor", "av_native_bit_xor"),
    ("bit::not", "av_native_bit_not"),
    ("bit::shl", "av_native_bit_shl"),
    ("bit::shr", "av_native_bit_shr"),
    ("bit::rotl", "av_native_bit_rotl"),
    ("bit::rotr", "av_native_bit_rotr"),
    ("bit::count_ones", "av_native_bit_count_ones"),
    ("bit::leading_zeros", "av_native_bit_leading_zeros"),
    ("bit::trailing_zeros", "av_native_bit_trailing_zeros"),
    ("bit::swap_bytes", "av_native_bit_swap_bytes"),
    ("bit::to_hex", "av_native_bit_to_hex"),
    ("bit::from_hex", "av_native_bit_from_hex"),
    // Raw pointers
    ("ptr::null", "av_native_ptr_null"),
    ("ptr::is_null", "av_native_ptr_is_null"),
    ("ptr::offset", "av_native_ptr_offset"),
    ("ptr::read_i64", "av_native_ptr_read_i64"),
    ("ptr::write_i64", "av_native_ptr_write_i64"),
    ("ptr::read_u64", "av_native_ptr_read_u64"),
    ("ptr::write_u64", "av_native_ptr_write_u64"),
    ("ptr::read_f64", "av_native_ptr_read_f64"),
    ("ptr::write_f64", "av_native_ptr_write_f64"),
    ("ptr::read_u8", "av_native_ptr_read_u8"),
    ("ptr::write_u8", "av_native_ptr_write_u8"),
    ("ptr::read_cstr", "av_native_ptr_read_cstr"),
    ("ptr::write_cstr", "av_native_ptr_write_cstr"),
    // Platform queries
    ("cpu::cores", "av_native_cpu_cores"),
    ("cpu::arch", "av_native_cpu_arch"),
    ("cpu::os", "av_native_cpu_os"),
    ("cpu::page_size", "av_native_cpu_page_size"),
    ("cpu::volatile_read", "av_native_ptr_read_i64"),
    ("cpu::volatile_write", "av_native_ptr_write_i64"),
    // C ABI / FFI shims
    ("malloc", "av_native_malloc"),
    ("calloc", "av_native_calloc"),
    ("realloc", "av_native_realloc"),
    ("memcpy", "av_native_memcpy"),
    ("memmove", "av_native_memmove"),
    ("memset", "av_native_memset"),
    ("memcmp", "av_native_memcmp"),
    ("strlen", "av_native_strlen"),
    ("strcmp", "av_native_strcmp"),
    ("strcpy", "av_native_strcpy"),
    ("atoi", "av_native_atoi"),
    ("atof", "av_native_atof"),
    ("abs", "av_native_c_abs"),
    ("labs", "av_native_c_abs"),
    ("llabs", "av_native_c_abs"),
    ("cstr_from", "av_native_cstr_from"),
    ("cstr_to_string", "av_native_cstr_to_string"),
];

/// Returns the C symbol implementing `name`, if it is AOT-supported.
#[must_use]
pub fn symbol(name: &str) -> Option<&'static str> {
    NATIVE_FUNCTIONS
        .iter()
        .find_map(|(aurora, c)| (*aurora == name).then_some(*c))
}

/// Returns true when `name` is implemented by the AOT runtime.
#[must_use]
pub fn is_supported(name: &str) -> bool {
    symbol(name).is_some()
}
