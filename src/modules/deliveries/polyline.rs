//! Decoding Google's encoded polyline format (precision 5), which providers
//! use for the delivery route (Zomato's `mapData.paths[].polyline`). Pure, so
//! it is unit-tested.
//!
//! Each coordinate is the difference from the previous one, ×1e5, zig-zag
//! encoded, in 5-bit chunks offset by 63 into printable ASCII.
//! <https://developers.google.com/maps/documentation/utilities/polylinealgorithm>

use super::model::LatLon;

/// Routes longer than this are cut (a city delivery has a few hundred).
const MAX_POINTS: usize = 5_000;

/// The points of an encoded polyline; `None` when it's malformed. Points
/// that aren't valid positions are skipped.
pub fn decode(encoded: &str) -> Option<Vec<LatLon>> {
    let bytes = encoded.as_bytes();
    let mut index = 0;
    let (mut lat, mut lon) = (0i64, 0i64);
    let mut points = Vec::new();
    while index < bytes.len() && points.len() < MAX_POINTS {
        lat += next_value(bytes, &mut index)?;
        lon += next_value(bytes, &mut index)?;
        if let Some(point) = LatLon::new(lat as f64 / 1e5, lon as f64 / 1e5) {
            points.push(point);
        }
    }
    Some(points)
}

/// One zig-zag encoded value starting at `index`, advancing past it.
fn next_value(bytes: &[u8], index: &mut usize) -> Option<i64> {
    let mut result = 0i64;
    let mut shift = 0;
    loop {
        let chunk = i64::from(*bytes.get(*index)?) - 63;
        if !(0..64).contains(&chunk) || shift > 60 {
            return None;
        }
        *index += 1;
        result |= (chunk & 0x1f) << shift;
        shift += 5;
        if chunk < 0x20 {
            break;
        }
    }
    Some(if result & 1 == 1 {
        !(result >> 1)
    } else {
        result >> 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(point: LatLon, lat: f64, lon: f64) -> bool {
        (point.lat - lat).abs() < 1e-6 && (point.lon - lon).abs() < 1e-6
    }

    #[test]
    fn decodes_googles_example() {
        let points = decode("_p~iF~ps|U_ulLnnqC_mqNvxq`@").unwrap();
        assert_eq!(points.len(), 3);
        assert!(close(points[0], 38.5, -120.2));
        assert!(close(points[1], 40.7, -120.95));
        assert!(close(points[2], 43.252, -126.453));
    }

    #[test]
    fn an_empty_line_has_no_points() {
        assert_eq!(decode(""), Some(Vec::new()));
    }

    #[test]
    fn a_truncated_or_garbled_line_is_rejected() {
        // Cut mid-value, and a byte outside the alphabet.
        assert!(decode("_p~iF~ps|U_ulLnnqC_mq").is_none());
        assert!(decode("_p~iF\u{7f}").is_none());
    }
}
