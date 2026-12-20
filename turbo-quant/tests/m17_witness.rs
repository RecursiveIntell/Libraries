use turbo_quant::PolarQuantizer;

// M-17: a finite inner product paired with overflowed squared norms must not
// return Ok(inf) as a valid distance.
#[test]
fn overflowed_squared_distance_is_refused_not_returned_as_infinity() {
    let q = PolarQuantizer::new(8, 4, 7).unwrap();
    let code = q.encode(&[1.0_f32; 8]).unwrap();
    // Large enough that the squared norm overflows f32 (~3.4e38) while the
    // inner product stays finite (observed: ip finite, distance inf at 1e19).
    let query = [1.0e19_f32; 8];
    let result = q.l2_distance_estimate(&code, &query);
    assert!(
        result.is_err(),
        "overflowed distance must be a typed error, got {result:?}"
    );
}

#[test]
fn ordinary_distances_are_unchanged() {
    let q = PolarQuantizer::new(8, 4, 7).unwrap();
    let code = q.encode(&[1.0_f32; 8]).unwrap();
    let query = [1.0_f32; 8];
    let d = q.l2_distance_estimate(&code, &query).unwrap();
    assert!(d.is_finite() && d >= 0.0);
}
