//! Loading quantizers from their stored form: old files keep working, damaged ones are errors.

use serde_json::{json, Value};
use turbo_quant::{
    FastHadamardRotation, KvCacheCompressor, KvCacheConfig, PolarQuantizer, QjlQuantizer, Rotation,
    RotationKind, SearchOptions, StoredRotation, TurboMode, TurboQuantizer, TurboSidecarIndex,
};

fn load<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_str(&value.to_string()).map_err(|error| error.to_string())
}

fn stored(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

/// The keys, lengths and kinds of a stored value, without its numbers.
fn layout(value: &Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, field)| (key.clone(), layout(field)))
            .collect(),
        Value::Array(items) => items.iter().map(layout).collect(),
        Value::Number(_) => json!("number"),
        other => other.clone(),
    }
}

/// Both files were written by version 0.2.4, with the scores it gave.
#[test]
fn indexes_written_by_an_earlier_version_load_and_score_the_same() {
    for text in [
        include_str!("fixtures/sidecar_index_0_2_4_fast.json"),
        include_str!("fixtures/sidecar_index_0_2_4_stored.json"),
    ] {
        let file: Value = serde_json::from_str(text).unwrap();
        let index: TurboSidecarIndex<u32> = load(&file["index"]).unwrap();
        let query: Vec<f32> = load(&file["query"]).unwrap();
        let expected: Vec<(u32, f32)> = load(&file["scores"]).unwrap();

        let options = SearchOptions {
            top_k: 3,
            oversample: 1,
        };
        let (hits, _) = index.search(&query, options).unwrap();

        assert_eq!(hits.len(), expected.len());
        for (hit, (id, score)) in hits.iter().zip(expected) {
            assert_eq!(hit.id, id);
            assert!(
                (hit.approximate_score - score).abs() < 1e-5,
                "{hit:?} {score}"
            );
        }
        assert_eq!(
            layout(&stored(&index)),
            layout(&file["index"]),
            "the stored form is the same"
        );
    }
}

#[test]
fn a_hadamard_rotation_with_wrong_sizes_is_refused() {
    let good = stored(FastHadamardRotation::new(8, 1).unwrap());
    assert!(load::<FastHadamardRotation>(&good).is_ok());

    let odd = json!({"dim": 6, "seed": 1, "signs": [1.0, 1.0, 1.0, 1.0, 1.0, 1.0]});
    assert!(load::<FastHadamardRotation>(&odd).is_err());
    let empty = json!({"dim": 0, "seed": 1, "signs": []});
    assert!(load::<FastHadamardRotation>(&empty).is_err());
    for (key, value) in [
        ("dim", json!(16)),
        ("dim", json!(1_u64 << 60)),
        ("signs", json!([1.0])),
        ("seed", json!(2)),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(load::<FastHadamardRotation>(&bad).is_err(), "{key}");
    }
}

#[test]
fn a_stored_matrix_with_wrong_sizes_is_an_error_and_not_a_panic() {
    let good = stored(StoredRotation::new(4, 1).unwrap());
    assert!(load::<StoredRotation>(&good).is_ok());

    let mut short = good.clone();
    short["matrix"]["data"] = json!([1.0, 0.0]);
    let mut huge = good.clone();
    huge["matrix"]["rows"] = json!(u64::MAX);
    let mut other_shape = good.clone();
    other_shape["matrix"]["rows"] = json!(2);
    other_shape["matrix"]["cols"] = json!(8);
    let mut other_dim = good.clone();
    other_dim["dim"] = json!(6);
    for bad in [short, huge, other_shape, other_dim] {
        assert!(load::<StoredRotation>(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_qjl_quantizer_with_wrong_sizes_is_refused() {
    let quantizer = QjlQuantizer::new(8, 4, 1).unwrap();
    let good = stored(&quantizer);
    assert!(load::<QjlQuantizer>(&good).is_ok());

    for (key, value) in [
        ("projection_matrix", json!([0.5, 0.5, 0.5, 0.5])),
        ("projections", json!(64)),
        ("dim", json!(1024)),
        ("dim", json!(0)),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(load::<QjlQuantizer>(&bad).is_err(), "{key}");
    }
}

#[test]
fn a_qjl_quantizer_takes_its_matrix_from_the_seed() {
    let quantizer = QjlQuantizer::new(4, 16, 1).unwrap();
    let mut altered = stored(&quantizer);
    altered["projection_matrix"] = json!(vec![0.0; 64]);
    let loaded: QjlQuantizer = load(&altered).unwrap();
    let vector = [0.5, -1.0, 0.25, 2.0];
    assert_eq!(
        loaded.sketch(&vector).unwrap(),
        quantizer.sketch(&vector).unwrap()
    );
}

#[test]
fn parts_that_do_not_belong_together_are_refused() {
    let polar = stored(PolarQuantizer::new(8, 4, 1).unwrap());
    assert!(load::<PolarQuantizer>(&polar).is_ok());
    for (key, value) in [("dim", json!(16)), ("bits", json!(0)), ("bits", json!(40))] {
        let mut bad = polar.clone();
        bad[key] = value;
        assert!(load::<PolarQuantizer>(&bad).is_err(), "{key}");
    }

    for mode in [TurboMode::PolarOnly, TurboMode::PolarWithQjl] {
        let quantizer = TurboQuantizer::new_with_mode(8, 6, 4, 1, mode).unwrap();
        let good = stored(&quantizer);
        let loaded: TurboQuantizer = load(&good).unwrap();
        assert_eq!(loaded.profile(), quantizer.profile());

        for (key, value) in [("dim", json!(16)), ("bits", json!(9)), ("seed", json!(2))] {
            let mut bad = good.clone();
            bad[key] = value;
            assert!(load::<TurboQuantizer>(&bad).is_err(), "{mode:?} {key}");
        }
        let mut other_mode = good.clone();
        other_mode["qjl"] = match mode {
            TurboMode::PolarOnly => stored(QjlQuantizer::new(8, 4, 1).unwrap()),
            TurboMode::PolarWithQjl => Value::Null,
        };
        assert!(load::<TurboQuantizer>(&other_mode).is_err(), "{mode:?}");
    }
}

#[test]
fn a_damaged_quantizer_inside_a_larger_type_is_refused() {
    let mut cache = KvCacheCompressor::new(KvCacheConfig {
        head_dim: 8,
        bits: 6,
        projections: 4,
        seed: 1,
    })
    .unwrap();
    cache.compress_token(&[0.5; 8], &[0.25; 8]).unwrap();
    let mut bad = stored(&cache);
    assert!(load::<KvCacheCompressor>(&bad).is_ok());
    bad["key_quantizer"]["qjl"]["projection_matrix"] = json!([0.5]);
    assert!(load::<KvCacheCompressor>(&bad).is_err());

    let quantizer = TurboQuantizer::new_with_mode_and_rotation(
        8,
        6,
        4,
        1,
        TurboMode::PolarWithQjl,
        RotationKind::FastHadamard,
    )
    .unwrap();
    let mut bad = stored(TurboSidecarIndex::<u32>::new(quantizer));
    bad["quantizer"]["polar"]["rotation"]["FastHadamard"]["signs"] = json!([1.0, 1.0]);
    assert!(load::<TurboSidecarIndex<u32>>(&bad).is_err());
}

#[test]
fn rotations_still_work_after_loading() {
    let rotation = FastHadamardRotation::new(8, 3).unwrap();
    let loaded: FastHadamardRotation = load(&stored(&rotation)).unwrap();
    let input = [1.0, -2.0, 0.5, 0.0, 3.0, -0.25, 1.5, 2.0];
    let (mut before, mut after) = ([0.0; 8], [0.0; 8]);
    rotation.apply(&input, &mut before).unwrap();
    loaded.apply(&input, &mut after).unwrap();
    assert_eq!(before, after);
}
