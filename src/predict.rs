//! The two predictors of circle-aim 300 rate.
//!
//! B0 (baseline): exponentially weighted mean of earlier plays.
//! C1 (candidate): ridge regression on map features, the B0 value and the
//! tablet area.

use crate::store::Play;

/// Exponentially weighted mean of `history` (oldest first). `None` if empty.
pub fn ewma(history: &[f64], alpha: f64) -> Option<f64> {
    let mut it = history.iter();
    let mut v = *it.next()?;
    for &x in it {
        v += alpha * (x - v);
    }
    Some(v)
}

pub const FEATURE_NAMES: [&str; 10] = [
    "cs", "od", "ar", "bpm", "jump_mean", "jump_p90", "vel_mean", "trailing_acc", "ln_area_w", "ln_area_h",
];
pub const AREA_COLS: [usize; 2] = [8, 9];

/// Feature row for a play. `trailing` is the B0 value known before the session.
pub fn features(p: &Play, trailing: f64) -> Vec<f64> {
    features_with_area(p, trailing, p.area_w_mm, p.area_h_mm)
}

pub fn features_with_area(p: &Play, trailing: f64, w: f64, h: f64) -> Vec<f64> {
    vec![
        p.cs,
        p.od,
        p.ar,
        p.bpm,
        p.jump_mean,
        p.jump_p90,
        p.vel_mean,
        trailing,
        w.max(1e-6).ln(),
        h.max(1e-6).ln(),
    ]
}

/// Ridge regression on standardized features with an unpenalized intercept.
/// Columns that are constant in the training data are dropped.
#[derive(Clone, Debug)]
pub struct Ridge {
    cols: Vec<usize>,
    mean: Vec<f64>,
    std: Vec<f64>,
    beta: Vec<f64>,
    intercept: f64,
}

impl Ridge {
    pub fn fit(x: &[Vec<f64>], y: &[f64], lambda: f64) -> Option<Ridge> {
        let n = x.len();
        if n == 0 || n != y.len() {
            return None;
        }
        let p = x[0].len();
        let nf = n as f64;
        let (mut cols, mut mean, mut std) = (Vec::new(), Vec::new(), Vec::new());
        for c in 0..p {
            let m = x.iter().map(|r| r[c]).sum::<f64>() / nf;
            let s = (x.iter().map(|r| (r[c] - m).powi(2)).sum::<f64>() / nf).sqrt();
            if s > 1e-9 && s.is_finite() {
                cols.push(c);
                mean.push(m);
                std.push(s);
            }
        }
        let k = cols.len();
        let ymean = y.iter().sum::<f64>() / nf;
        let mut a = vec![vec![0.0; k + 1]; k];
        for (r, &yv) in x.iter().zip(y) {
            let z: Vec<f64> = (0..k).map(|j| (r[cols[j]] - mean[j]) / std[j]).collect();
            for i in 0..k {
                for j in 0..k {
                    a[i][j] += z[i] * z[j];
                }
                a[i][k] += z[i] * (yv - ymean);
            }
        }
        for (i, row) in a.iter_mut().enumerate() {
            row[i] += lambda;
        }
        let beta = solve(a)?;
        Some(Ridge { cols, mean, std, beta, intercept: ymean })
    }

    /// Raw linear prediction (not clamped).
    pub fn predict_raw(&self, row: &[f64]) -> f64 {
        self.intercept
            + (0..self.cols.len())
                .map(|j| self.beta[j] * (row[self.cols[j]] - self.mean[j]) / self.std[j])
                .sum::<f64>()
    }

    /// Prediction clamped to a valid accuracy in [0, 1].
    pub fn predict(&self, row: &[f64]) -> f64 {
        self.predict_raw(row).clamp(0.0, 1.0)
    }

    /// True if the given input column varied in training and is in the model.
    pub fn uses(&self, col: usize) -> bool {
        self.cols.contains(&col)
    }
}

/// Gaussian elimination with partial pivoting on an augmented k x (k+1) matrix.
fn solve(mut a: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let k = a.len();
    for c in 0..k {
        let piv = (c..k).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[piv][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, piv);
        for r in 0..k {
            if r != c {
                let f = a[r][c] / a[c][c];
                if f != 0.0 {
                    for j in c..=k {
                        a[r][j] -= f * a[c][j];
                    }
                }
            }
        }
    }
    Some((0..k).map(|i| a[i][k] / a[i][i]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewma_weights_recent_values() {
        assert_eq!(ewma(&[], 0.1), None);
        assert_eq!(ewma(&[0.8], 0.1), Some(0.8));
        let v = ewma(&[0.0, 1.0], 0.25).unwrap();
        assert!((v - 0.25).abs() < 1e-12);
    }

    #[test]
    fn ridge_recovers_a_linear_relation() {
        // y = 1 + 2a - 3b, third column constant (must be dropped).
        let mut x = Vec::new();
        let mut y = Vec::new();
        for i in 0..50 {
            let a = (i % 7) as f64;
            let b = (i % 5) as f64 * 0.5;
            x.push(vec![a, b, 4.0]);
            y.push(1.0 + 2.0 * a - 3.0 * b);
        }
        let m = Ridge::fit(&x, &y, 1e-9).unwrap();
        assert!(!m.uses(2));
        assert!((m.predict_raw(&[3.0, 1.0, 4.0]) - 4.0).abs() < 1e-6);
    }
}
