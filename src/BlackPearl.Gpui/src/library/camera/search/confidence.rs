//! Estimate relevance from the evidence for this image and its gallery.
//! All searches use the same user-selected percentage. The estimator
//! takes no word, language, category or identity as input.
use super::encoder::Vector;

pub(super) struct Calibration {
    intercept: f32,
    best: f32,
    gap_weight: f32,
}

impl Calibration {
    // The logistic fit uses similarities in hundredths. Estimate the
    // gallery background from the lower quartile, and account for the
    // projection of the query onto a generic description.
    pub fn fit(
        scores: impl ExactSizeIterator<Item = f32> + Clone,
        query: &Vector,
        background: &Vector,
    ) -> Self {
        let best = 100. * scores.clone().fold(f32::NEG_INFINITY, f32::max);
        let length = query.iter().map(|x| x * x).sum::<f32>().sqrt();
        let projection = query
            .iter()
            .zip(background)
            .map(|(x, y)| x * y)
            .sum::<f32>()
            / length.max(f32::EPSILON);
        let mut samples: Vec<_> = scores.collect();
        let position = (samples.len() - 1) as f32 / 4.;
        let lower = position as usize;
        let (_, a, tail) = samples.select_nth_unstable_by(lower, f32::total_cmp);
        let quartile =
            *a + position.fract() * (tail.iter().copied().reduce(f32::min).unwrap_or(*a) - *a);
        Self {
            intercept: -0.7149 - 37.235 * quartile
                + 1.9664 * (best - 1.).min(0.)
                + 14.5998 * projection,
            best,
            // A standout photo is a poor reference if most files also
            // match. Fade the gap penalty over the last hundredth below
            // zero. At zero, at least three quarters beat the background.
            gap_weight: (-100. * quartile).clamp(0., 1.),
        }
    }

    fn percent(&self, score: f32) -> f32 {
        let score = 100. * score;
        let gap = (self.best - score - 2.).clamp(0., 2.);
        let logit = self.intercept + 0.88625 * score - 1.3097 * self.gap_weight * gap;
        100. / (1. + (-logit).exp())
    }

    pub fn accepts(&self, score: f32, minimum: u8) -> bool {
        self.percent(score) >= f32::from(minimum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::camera::search::{BROAD_CONFIDENCE, DEFAULT_CONFIDENCE};

    #[test]
    fn every_percentage_filters_the_same_ranking() {
        let mut query = [0.; 512];
        query[0] = 0.38;
        let background = [0.; 512];

        for scores in [
            vec![0.04],
            vec![0.04; 30],
            vec![-0.05, -0.02, 0., 0.01, 0.025, 0.04, 0.08],
        ] {
            let fit = Calibration::fit(scores.iter().copied(), &query, &background);
            let mut previous = 0.;
            for score in scores {
                let pct = fit.percent(score);
                assert!((previous..=100.).contains(&pct));
                previous = pct;
                assert!(
                    !fit.accepts(score, DEFAULT_CONFIDENCE) || fit.accepts(score, BROAD_CONFIDENCE)
                );
            }
            assert!(!fit.accepts(f32::NAN, DEFAULT_CONFIDENCE));
        }
    }

    #[test]
    fn scaling_the_query_does_not_change_its_projection() {
        let mut query = [0.; 512];
        let mut background = [0.; 512];
        background[0] = 0.1;
        let scores = [-0.05, -0.025, 0., 0.031, 0.04];
        query[0] = 0.25;
        let short = Calibration::fit(scores.into_iter(), &query, &background);
        query[0] = 0.5;
        let long = Calibration::fit(scores.into_iter(), &query, &background);
        for score in scores {
            assert_eq!(short.percent(score), long.percent(score));
        }
    }

    #[test]
    fn a_standout_file_does_not_hide_matches_in_a_similar_album() {
        let mut query = [0.; 512];
        query[0] = 0.4;
        let background = [0.; 512];
        let estimate = |base, best| {
            let scores = [base, base, 0.01, 0.02, best];
            Calibration::fit(scores.into_iter(), &query, &background).percent(0.01)
        };
        assert_eq!(estimate(0.001, 0.025), estimate(0.001, 0.08));
        assert!(estimate(-0.02, 0.025) > estimate(-0.02, 0.08));
    }

    #[test]
    fn confidence_is_an_inclusive_absolute_minimum() {
        let model = Calibration {
            intercept: 0.,
            best: 0.,
            gap_weight: 1.,
        };
        assert_eq!(model.percent(0.), 50.);
        assert!(model.accepts(0., 50));
        assert!(!model.accepts(0., 51));
        let mut query = [0.; 512];
        query[0] = 0.45;
        let background = [0.; 512];
        let weak = Calibration::fit([0.005].into_iter(), &query, &background);
        assert!(!weak.accepts(0.005, DEFAULT_CONFIDENCE));
        let strong = Calibration::fit([0.1].into_iter(), &query, &background);
        assert!(strong.accepts(0.1, DEFAULT_CONFIDENCE));
    }
}
