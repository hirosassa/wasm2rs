//! The pinned number of directives each vendored `.wast` file skips.

use std::cmp::Ordering;

/// `(file, skipped)` for every vendored file under `tests/spec/` that skips anything,
/// sorted by file; a file that is not listed must skip nothing. The count does not depend on
/// the host, the features or the transpile options a file is replayed with.
const EXPECTED_SKIPS: &[(&str, usize)] = &[
    ("align", 46),
    ("align64", 46),
    ("array", 29),
    ("array_copy", 40),
    ("array_fill", 27),
    ("array_init_data", 31),
    ("array_init_elem", 33),
    ("array_new_elem", 13),
    ("block", 15),
    ("br_on_cast", 30),
    ("br_on_cast_fail", 30),
    ("call_indirect", 11),
    ("const", 76),
    ("elem", 9),
    ("extern", 18),
    ("f32", 2),
    ("f64", 2),
    ("float_literals", 78),
    ("func", 23),
    ("global", 3),
    ("i16x8_relaxed_q15mulr_s", 1),
    ("i31", 71),
    ("i32", 2),
    ("i64", 2),
    ("i8x16_relaxed_swizzle", 3),
    ("if", 24),
    ("imports", 118),
    ("imports2", 13),
    ("imports4", 11),
    ("int_literals", 20),
    ("linking", 55),
    ("load", 13),
    ("load64", 13),
    ("loop", 15),
    ("memory", 4),
    ("memory64", 1),
    ("memory_grow", 41),
    ("memory_grow64", 2),
    ("ref_cast", 45),
    ("ref_eq", 83),
    ("ref_test", 71),
    ("relaxed_dot_product", 3),
    ("relaxed_laneselect", 6),
    ("relaxed_madd_nmadd", 8),
    ("relaxed_min_max", 12),
    ("return_call_indirect", 11),
    ("simd_address", 2),
    ("simd_align", 34),
    ("simd_bit_shift", 15),
    ("simd_boolean", 4),
    ("simd_const", 181),
    ("simd_conversions", 30),
    ("simd_f32x4", 8),
    ("simd_f32x4_cmp", 6),
    ("simd_f32x4_pmin_pmax", 8),
    ("simd_f32x4_rounding", 16),
    ("simd_f64x2_cmp", 6),
    ("simd_f64x2_pmin_pmax", 8),
    ("simd_f64x2_rounding", 16),
    ("simd_i16x8_arith2", 2),
    ("simd_i16x8_sat_arith", 4),
    ("simd_i32x4_arith2", 12),
    ("simd_i32x4_cmp", 10),
    ("simd_i8x16_arith2", 6),
    ("simd_i8x16_sat_arith", 12),
    ("simd_lane", 106),
    ("simd_load", 3),
    ("simd_load_extend", 6),
    ("simd_load_splat", 4),
    ("simd_load_zero", 6),
    ("simd_splat", 1),
    ("simd_store", 3),
    ("store", 7),
    ("struct", 20),
    ("table", 10),
    ("table64", 2),
    ("table_grow", 5),
    ("table_grow64", 2),
    ("table_init", 2),
    ("table_init64", 2),
    ("threads/imports", 90),
    ("threads/memory", 5),
    ("type-equivalence", 1),
    ("type-rec", 2),
    ("type-subtyping", 11),
];

fn expected_skips(file: &str) -> usize {
    EXPECTED_SKIPS
        .iter()
        .find(|(name, _)| *name == file)
        .map_or(0, |&(_, skipped)| skipped)
}

/// `Err` says how the skip count of `file` differs from the pinned one. Fewer skips fail
/// too: an unlowered pin would let the gain be lost again unnoticed.
pub fn check_skips(file: &str, skipped: usize) -> Result<(), String> {
    let expected = expected_skips(file);
    let advice = match skipped.cmp(&expected) {
        Ordering::Equal => return Ok(()),
        Ordering::Greater => "a regression: the skip reasons are listed in the output above",
        Ordering::Less => "an improvement: lower the pin to keep it",
    };
    Err(format!(
        "{file}: {skipped} directives skipped, expected {expected} ({advice}; \
         pins are in tests/it/spec_wast/skips.rs)"
    ))
}

#[test]
fn more_skips_than_pinned_are_a_regression() {
    let err = check_skips("align", expected_skips("align") + 1).unwrap_err();
    assert!(err.contains("align: "), "{err}");
    assert!(err.contains("regression"), "{err}");
}

#[test]
fn fewer_skips_than_pinned_ask_for_the_pin_to_be_lowered() {
    let err = check_skips("align", expected_skips("align") - 1).unwrap_err();
    assert!(err.contains("lower"), "{err}");
}

#[test]
fn the_pinned_count_passes() {
    assert_eq!(expected_skips("align"), 46);
    assert_eq!(check_skips("align", 46), Ok(()));
}

#[test]
fn an_unlisted_file_must_skip_nothing() {
    assert_eq!(check_skips("fac", 0), Ok(()));
    assert!(check_skips("fac", 1).is_err());
}

#[test]
fn the_pins_are_sorted_nonzero_and_name_vendored_files() {
    assert!(EXPECTED_SKIPS.is_sorted_by(|a, b| a.0 < b.0));
    for &(file, skipped) in EXPECTED_SKIPS {
        assert!(skipped > 0, "{file}: drop the zero entry");
        let path = format!("{}/tests/spec/{file}.wast", env!("CARGO_MANIFEST_DIR"));
        assert!(
            std::path::Path::new(&path).is_file(),
            "{file}: no such file"
        );
    }
}
