//! Mesures de temps d'image de --bench. Chaque phase a sa propre série.

use std::time::Duration;

/// Réserver avant de démarrer le chronomètre, sans immobiliser des gigaoctets
/// si la ligne de commande demande un nombre d'images démesuré.
pub(crate) fn samples(frames: u32) -> Vec<Duration> {
    Vec::with_capacity(frames.min(65_536) as usize)
}

/// Médiane usuelle et rang supérieur pour les centiles, en millisecondes.
/// Le rang ceil(0,95 × n) laisse n / 20 valeurs au-dessus, le p99 en laisse
/// n / 100. Ainsi les petites séries gardent leur maximum en bout de courbe.
fn percentiles(times: &mut [Duration]) -> Option<[f64; 3]> {
    let n = times.len();
    let last = n.checked_sub(1)?;
    times.sort_unstable();
    // Même conversion que le pic de rendu. Arrondir seulement à l’affichage.
    let ms = |i: usize| times[i].as_secs_f64() * 1000.0;
    let median = (ms(last / 2) + ms(n / 2)) / 2.0;
    Some([median, ms(last - n / 20), ms(last - n / 100)])
}

pub(crate) fn report(phase: &str, mut times: Vec<Duration>) {
    if let Some([median, p95, p99]) = percentiles(&mut times) {
        println!(
            "[Mesure] {phase} (n={}), médiane {median:.3} ms, p95 {p95:.3} ms, p99 {p99:.3} ms.",
            times.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_single_and_repeated_times() {
        assert_eq!(percentiles(&mut []), None);
        assert_eq!(percentiles(&mut [Duration::ZERO]), Some([0.0; 3]));
        assert_eq!(
            percentiles(&mut [Duration::from_secs(1)]),
            Some([1000.0; 3])
        );
        let mut times = [8, 0, 2, 3, 2].map(Duration::from_millis);
        assert_eq!(percentiles(&mut times), Some([2.0, 8.0, 8.0]));
    }

    #[test]
    fn nearest_rank_includes_exact_boundaries() {
        for (n, expected) in [
            (2, [1.5, 2.0, 2.0]),
            (19, [10.0, 19.0, 19.0]),
            (20, [10.5, 19.0, 20.0]),
            (99, [50.0, 95.0, 99.0]),
            (100, [50.5, 95.0, 99.0]),
            (101, [51.0, 96.0, 100.0]),
        ] {
            let mut times: Vec<_> = (1..=n).rev().map(Duration::from_millis).collect();
            assert_eq!(percentiles(&mut times), Some(expected), "n={n}");
        }
    }

    #[test]
    fn median_keeps_half_a_nanosecond_and_accepts_long_frames() {
        let mut times = [1_000_001, 1_000_000].map(Duration::from_nanos);
        assert_eq!(
            percentiles(&mut times),
            Some([1.0000005, 1.000001, 1.000001])
        );
        let [median, p95, p99] = percentiles(&mut [Duration::MAX; 2]).unwrap();
        assert!(median.is_finite() && median == p95 && p95 == p99);
    }
}
