//! Small numeric tools: a dense [`Matrix`] with a linear solver, [`Polynomial`] and
//! special functions ([`bessel_i0`], the complete elliptic integral [`elliptic_k`] and
//! the Jacobi elliptic functions [`jacobi_sn_cn_dn`]). All `f64`, for design-time
//! work (filter design, fitting, analysis); constructors and products allocate.

use std::f64::consts::FRAC_PI_2;
use std::ops::{Index, IndexMut};

pub use crate::window::bessel_i0;

/// A dense row-major matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct Matrix {
    rows: usize,
    columns: usize,
    data: Vec<f64>,
}

impl Matrix {
    /// Zeros.
    pub fn new(rows: usize, columns: usize) -> Self {
        Self {
            rows,
            columns,
            data: vec![0.0; rows * columns],
        }
    }

    /// From row-major values (`values.len()` must be `rows × columns`; missing values are
    /// zero, extra ones dropped).
    pub fn from_rows(rows: usize, columns: usize, values: &[f64]) -> Self {
        let mut matrix = Self::new(rows, columns);
        let count = matrix.data.len().min(values.len());
        matrix.data[..count].copy_from_slice(&values[..count]);
        matrix
    }

    /// The `size` × `size` identity.
    pub fn identity(size: usize) -> Self {
        let mut matrix = Self::new(size, size);
        for index in 0..size {
            matrix[(index, index)] = 1.0;
        }
        matrix
    }

    /// The symmetric Toeplitz matrix whose first column is `column[..size]`.
    pub fn toeplitz(column: &[f64], size: usize) -> Self {
        let mut matrix = Self::new(size, size);
        for row in 0..size {
            for col in 0..size {
                matrix[(row, col)] = column.get(row.abs_diff(col)).copied().unwrap_or(0.0);
            }
        }
        matrix
    }

    /// The Hankel matrix `m[i][j] = values[i + j + offset]`.
    pub fn hankel(values: &[f64], size: usize, offset: usize) -> Self {
        let mut matrix = Self::new(size, size);
        for row in 0..size {
            for col in 0..size {
                matrix[(row, col)] = values.get(row + col + offset).copied().unwrap_or(0.0);
            }
        }
        matrix
    }

    /// How many rows.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// How many columns.
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// Whether there are as many rows as columns.
    pub fn is_square(&self) -> bool {
        self.rows == self.columns
    }

    /// Row `row`'s values.
    ///
    /// # Panics
    ///
    /// Past the last row.
    pub fn row(&self, row: usize) -> &[f64] {
        &self.data[row * self.columns..(row + 1) * self.columns]
    }

    /// Rows and columns exchanged.
    pub fn transposed(&self) -> Self {
        let mut out = Self::new(self.columns, self.rows);
        for row in 0..self.rows {
            for col in 0..self.columns {
                out[(col, row)] = self[(row, col)];
            }
        }
        out
    }

    /// Exchanges rows `a` and `b`.
    ///
    /// # Panics
    ///
    /// If either is out of range.
    pub fn swap_rows(&mut self, a: usize, b: usize) {
        if a != b {
            for col in 0..self.columns {
                self.data
                    .swap(a * self.columns + col, b * self.columns + col);
            }
        }
    }

    /// Matrix product; `None` if the shapes don't chain.
    pub fn multiply(&self, other: &Matrix) -> Option<Matrix> {
        if self.columns != other.rows {
            return None;
        }
        let mut out = Self::new(self.rows, other.columns);
        for row in 0..self.rows {
            for k in 0..self.columns {
                let a = self[(row, k)];
                for col in 0..other.columns {
                    out[(row, col)] += a * other[(k, col)];
                }
            }
        }
        Some(out)
    }

    /// Element-wise combination of two same-shaped matrices.
    fn zip(&self, other: &Matrix, op: impl Fn(f64, f64) -> f64) -> Option<Matrix> {
        if (self.rows, self.columns) != (other.rows, other.columns) {
            return None;
        }
        let data = self.data.iter().zip(&other.data).map(|(a, b)| op(*a, *b));
        Some(Self {
            rows: self.rows,
            columns: self.columns,
            data: data.collect(),
        })
    }

    /// `self + other`, or `None` if the sizes differ.
    pub fn add(&self, other: &Matrix) -> Option<Matrix> {
        self.zip(other, |a, b| a + b)
    }

    /// `self - other`, or `None` if the sizes differ.
    pub fn subtract(&self, other: &Matrix) -> Option<Matrix> {
        self.zip(other, |a, b| a - b)
    }

    /// Element-wise (Hadamard) product.
    pub fn hadamard(&self, other: &Matrix) -> Option<Matrix> {
        self.zip(other, |a, b| a * b)
    }

    /// Every element times `factor`.
    pub fn scaled(&self, factor: f64) -> Matrix {
        let mut out = self.clone();
        out.data.iter_mut().for_each(|x| *x *= factor);
        out
    }

    /// Solves `self · x = b` by Gaussian elimination with partial pivoting; `None` if
    /// the matrix isn't square, `b` is the wrong length, or it is singular.
    pub fn solve(&self, b: &[f64]) -> Option<Vec<f64>> {
        let n = self.rows;
        if !self.is_square() || b.len() != n {
            return None;
        }
        let mut a = self.data.clone();
        let mut x = b.to_vec();
        let scale = self.data.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        let regular = solve_in_place(&mut a, &mut x, scale * 1e-14);
        (regular && x.iter().all(|v| v.is_finite())).then_some(x)
    }
}

/// Solves the dense system `a · x = b` in place by Gaussian elimination with partial
/// pivoting: `a` is `b.len()` rows of `b.len()` values (left reduced), and `b` becomes
/// `x`. A column whose pivot isn't above `floor` in magnitude (NaN included) is
/// singular: elimination skips it and its unknown is left at zero, so the result is
/// always finite for finite input. Returns whether every pivot was regular; if not, the
/// other unknowns are only a best effort.
pub(crate) fn solve_in_place(a: &mut [f64], b: &mut [f64], floor: f64) -> bool {
    let n = b.len();
    debug_assert_eq!(a.len(), n * n);
    let regular = |pivot: f64| pivot.abs() > floor;
    let mut all_regular = true;
    for column in 0..n {
        let pivot = (column..n)
            .max_by(|&i, &j| a[i * n + column].abs().total_cmp(&a[j * n + column].abs()))
            .unwrap_or(column);
        if pivot != column {
            for k in 0..n {
                a.swap(column * n + k, pivot * n + k);
            }
            b.swap(column, pivot);
        }
        let diagonal = a[column * n + column];
        if !regular(diagonal) {
            all_regular = false;
            continue;
        }
        for row in column + 1..n {
            let factor = a[row * n + column] / diagonal;
            if factor == 0.0 {
                continue;
            }
            for k in column..n {
                a[row * n + k] -= factor * a[column * n + k];
            }
            b[row] -= factor * b[column];
        }
    }
    for row in (0..n).rev() {
        let sum: f64 = (row + 1..n).map(|k| a[row * n + k] * b[k]).sum();
        let diagonal = a[row * n + row];
        b[row] = if regular(diagonal) {
            (b[row] - sum) / diagonal
        } else {
            0.0
        };
    }
    all_regular
}

impl Index<(usize, usize)> for Matrix {
    type Output = f64;

    fn index(&self, (row, col): (usize, usize)) -> &f64 {
        &self.data[row * self.columns + col]
    }
}

impl IndexMut<(usize, usize)> for Matrix {
    fn index_mut(&mut self, (row, col): (usize, usize)) -> &mut f64 {
        &mut self.data[row * self.columns + col]
    }
}

/// A polynomial `c[0] + c[1]·x + c[2]·x² + ...` (coefficients lowest order first).
#[derive(Debug, Clone, PartialEq)]
pub struct Polynomial {
    coefficients: Vec<f64>,
}

impl Polynomial {
    /// From coefficients, lowest order first; none at all is the zero polynomial.
    pub fn new(coefficients: &[f64]) -> Self {
        Self {
            coefficients: if coefficients.is_empty() {
                vec![0.0]
            } else {
                coefficients.to_vec()
            },
        }
    }

    /// The coefficients, lowest order first.
    pub fn coefficients(&self) -> &[f64] {
        &self.coefficients
    }

    /// The highest power.
    pub fn order(&self) -> usize {
        self.coefficients.len() - 1
    }

    /// The value at `x` (Horner's rule; doesn't allocate).
    pub fn eval(&self, x: f64) -> f64 {
        self.coefficients
            .iter()
            .rev()
            .fold(0.0, |acc, c| acc * x + c)
    }

    /// Every coefficient times `gain`.
    pub fn with_gain(&self, gain: f64) -> Self {
        Self {
            coefficients: self.coefficients.iter().map(|c| c * gain).collect(),
        }
    }

    /// `self + other`.
    pub fn sum_with(&self, other: &Polynomial) -> Self {
        let len = self.coefficients.len().max(other.coefficients.len());
        let at = |p: &Polynomial, i: usize| p.coefficients.get(i).copied().unwrap_or(0.0);
        Self {
            coefficients: (0..len).map(|i| at(self, i) + at(other, i)).collect(),
        }
    }

    /// `self × other`.
    pub fn product_with(&self, other: &Polynomial) -> Self {
        let mut coefficients = vec![0.0; self.coefficients.len() + other.coefficients.len() - 1];
        for (i, a) in self.coefficients.iter().enumerate() {
            for (j, b) in other.coefficients.iter().enumerate() {
                coefficients[i + j] += a * b;
            }
        }
        Self { coefficients }
    }
}

/// The complete elliptic integral of the first kind K(k), modulus `k` in 0..1, by the
/// arithmetic-geometric mean (infinite at k = 1, NaN outside 0..=1).
pub fn elliptic_k(k: f64) -> f64 {
    if !(0.0..=1.0).contains(&k) {
        return f64::NAN;
    }
    let (mut a, mut b) = (1.0, (1.0 - k * k).sqrt());
    if b == 0.0 {
        return f64::INFINITY;
    }
    for _ in 0..32 {
        let next = (0.5 * (a + b), (a * b).sqrt());
        (a, b) = next;
        if (a - b).abs() <= 1e-16 * a {
            break;
        }
    }
    FRAC_PI_2 / a
}

/// The Jacobi elliptic functions sn, cn and dn of `u` for modulus `k` in 0..=1, by the
/// descending Landen (AGM) transformation. sn(u, 0) = sin u and sn(u, 1) = tanh u.
pub fn jacobi_sn_cn_dn(u: f64, k: f64) -> (f64, f64, f64) {
    let m = k * k;
    if !(0.0..=1.0).contains(&m) || !u.is_finite() {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    if m < 1e-16 {
        return (u.sin(), u.cos(), 1.0);
    }
    if 1.0 - m < 1e-16 {
        let sech = 1.0 / u.cosh();
        return (u.tanh(), sech, sech);
    }
    // AGM sequence, then back-substitute the amplitude φ.
    const STEPS: usize = 16;
    let mut a = [0.0_f64; STEPS + 1];
    let mut c = [0.0_f64; STEPS + 1];
    a[0] = 1.0;
    let mut b = (1.0 - m).sqrt();
    c[0] = k;
    let mut n = 0;
    while n < STEPS && c[n].abs() > 1e-16 {
        a[n + 1] = 0.5 * (a[n] + b);
        c[n + 1] = 0.5 * (a[n] - b);
        b = (a[n] * b).sqrt();
        n += 1;
    }
    let mut phi = (1_u64 << n) as f64 * a[n] * u;
    for i in (1..=n).rev() {
        phi = 0.5 * (phi + (c[i] / a[i] * phi.sin()).asin());
    }
    let (sn, cn) = (phi.sin(), phi.cos());
    (sn, cn, (1.0 - m * sn * sn).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrices_multiply_and_solve() {
        let a = Matrix::from_rows(2, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let b = a.transposed();
        assert_eq!(b.row(2), [3.0, 6.0]);
        let product = a.multiply(&b).unwrap();
        assert_eq!(product, Matrix::from_rows(2, 2, &[14.0, 32.0, 32.0, 77.0]));
        assert!(a.multiply(&a).is_none());
        assert_eq!(a.add(&a).unwrap(), a.scaled(2.0));
        assert_eq!(a.subtract(&a).unwrap(), Matrix::new(2, 3));
        assert_eq!(a.hadamard(&a).unwrap().row(1), [16.0, 25.0, 36.0]);
        assert!(a.add(&b).is_none());
        let t = Matrix::toeplitz(&[2.0, 1.0], 3);
        assert_eq!(
            t,
            Matrix::from_rows(3, 3, &[2.0, 1.0, 0.0, 1.0, 2.0, 1.0, 0.0, 1.0, 2.0])
        );
        let h = Matrix::hankel(&[1.0, 2.0, 3.0, 4.0], 2, 1);
        assert_eq!(h, Matrix::from_rows(2, 2, &[2.0, 3.0, 3.0, 4.0]));
        // A system needing a pivot (zero in the top-left).
        let m = Matrix::from_rows(3, 3, &[0.0, 2.0, 1.0, 1.0, 1.0, 1.0, 2.0, 1.0, 3.0]);
        let x = m.solve(&[5.0, 6.0, 13.0]).unwrap();
        let back = m.multiply(&Matrix::from_rows(3, 1, &x)).unwrap();
        for (row, want) in [5.0, 6.0, 13.0].iter().enumerate() {
            assert!((back[(row, 0)] - want).abs() < 1e-12);
        }
        assert!(
            Matrix::from_rows(2, 2, &[1.0, 2.0, 2.0, 4.0])
                .solve(&[1.0, 2.0])
                .is_none()
        );
        assert!(Matrix::identity(2).solve(&[1.0]).is_none());
        assert_eq!(
            Matrix::identity(3).solve(&[1.0, 2.0, 3.0]).unwrap(),
            [1.0, 2.0, 3.0]
        );
    }

    #[test]
    fn a_singular_system_is_reported_and_stays_finite() {
        // x + y = 3 twice over: rank 1.
        let mut a = [1.0, 1.0, 1.0, 1.0];
        let mut b = [3.0, 3.0];
        assert!(!solve_in_place(&mut a, &mut b, 1e-12));
        assert_eq!(b, [3.0, 0.0], "the dependent unknown is left at zero");
        let singular = Matrix::from_rows(2, 2, &[1.0, 2.0, 2.0, 4.0]);
        assert_eq!(singular.solve(&[1.0, 2.0]), None);
        // All zeros (the least-squares design with no bands): every unknown is zero.
        let mut b = [1.0, 2.0];
        assert!(!solve_in_place(&mut [0.0; 4], &mut b, 1e-300));
        assert_eq!(b, [0.0, 0.0]);
    }

    #[test]
    fn polynomials_evaluate_add_and_multiply() {
        let p = Polynomial::new(&[1.0, -3.0, 2.0]); // 2x² − 3x + 1 = (2x − 1)(x − 1)
        assert_eq!(
            (p.order(), p.eval(1.0), p.eval(0.5), p.eval(2.0)),
            (2, 0.0, 0.0, 3.0)
        );
        let q = Polynomial::new(&[-1.0, 2.0]).product_with(&Polynomial::new(&[-1.0, 1.0]));
        assert_eq!(q, p);
        assert_eq!(
            p.sum_with(&Polynomial::new(&[1.0])).coefficients(),
            [2.0, -3.0, 2.0]
        );
        assert_eq!(p.with_gain(2.0).coefficients(), [2.0, -6.0, 4.0]);
        assert_eq!(Polynomial::new(&[]).eval(5.0), 0.0);
    }

    #[test]
    fn special_functions_match_known_values() {
        assert!((elliptic_k(0.0) - FRAC_PI_2).abs() < 1e-15);
        // K(1/√2) = Γ(1/4)² / (4√π).
        assert!(
            (elliptic_k(std::f64::consts::FRAC_1_SQRT_2) - 1.854_074_677_301_372).abs() < 1e-12
        );
        assert!((elliptic_k(0.9) - 2.280_549_138_422_77).abs() < 1e-12);
        assert_eq!(elliptic_k(1.0), f64::INFINITY);
        assert!(elliptic_k(1.5).is_nan());
        for u in [0.0, 0.3, 1.2, -2.0] {
            let (sn, cn, dn) = jacobi_sn_cn_dn(u, 0.0);
            assert!((sn - u.sin()).abs() < 1e-12 && (cn - u.cos()).abs() < 1e-12 && dn == 1.0);
            let (sn, _, _) = jacobi_sn_cn_dn(u, 1.0);
            assert!((sn - u.tanh()).abs() < 1e-12);
        }
        for k in [0.3, 0.7, 0.95] {
            let quarter = elliptic_k(k);
            let (sn, cn, dn) = jacobi_sn_cn_dn(quarter, k);
            assert!(
                (sn - 1.0).abs() < 1e-9 && cn.abs() < 1e-6,
                "sn(K) = 1 for k {k}"
            );
            assert!((dn - (1.0 - k * k).sqrt()).abs() < 1e-9);
            let (sn, cn, dn) = jacobi_sn_cn_dn(0.6, k);
            assert!((sn * sn + cn * cn - 1.0).abs() < 1e-12);
            assert!((dn * dn + k * k * sn * sn - 1.0).abs() < 1e-12);
        }
        // sn(0.5 | m = 0.5) from Abramowitz & Stegun tables.
        let (sn, _, _) = jacobi_sn_cn_dn(0.5, 0.5_f64.sqrt());
        assert!((sn - 0.470_750_473_655_657).abs() < 1e-12);
        assert!((bessel_i0(1.0) - 1.266_066).abs() < 1e-5);
    }
}
