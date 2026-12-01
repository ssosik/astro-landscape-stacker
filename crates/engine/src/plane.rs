//! Single-channel 2-D grids: float maps, boolean masks, label images.

use rayon::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Plane<T> {
    pub width: usize,
    pub height: usize,
    pub data: Vec<T>,
}

/// A binary mask (`true` = set).
pub type Mask = Plane<bool>;

impl<T: Copy + Send + Sync> Plane<T> {
    pub fn filled(width: usize, height: usize, v: T) -> Self {
        Self { width, height, data: vec![v; width * height] }
    }

    pub fn from_vec(width: usize, height: usize, data: Vec<T>) -> Self {
        assert_eq!(data.len(), width * height, "plane buffer size");
        Self { width, height, data }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> T {
        self.data[y * self.width + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: T) {
        self.data[y * self.width + x] = v;
    }

    pub fn row(&self, y: usize) -> &[T] {
        &self.data[y * self.width..(y + 1) * self.width]
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn same_shape<U>(&self, other: &Plane<U>) -> bool {
        self.width == other.width && self.height == other.height
    }

    /// Element-wise map, in parallel.
    pub fn map<U: Copy + Send + Sync>(&self, f: impl Fn(T) -> U + Sync + Send) -> Plane<U> {
        Plane { width: self.width, height: self.height, data: self.data.par_iter().map(|&v| f(v)).collect() }
    }

    /// Element-wise map over two planes of the same shape, in parallel.
    pub fn zip_map<U: Copy + Send + Sync, V: Copy + Send + Sync>(
        &self,
        other: &Plane<U>,
        f: impl Fn(T, U) -> V + Sync + Send,
    ) -> Plane<V> {
        assert!(self.same_shape(other), "plane shapes differ");
        Plane {
            width: self.width,
            height: self.height,
            data: self.data.par_iter().zip(&other.data).map(|(&a, &b)| f(a, b)).collect(),
        }
    }
}

impl Mask {
    pub fn count(&self) -> usize {
        self.data.par_iter().filter(|&&b| b).count()
    }

    pub fn any(&self) -> bool {
        self.data.par_iter().any(|&b| b)
    }

    pub fn not(&self) -> Mask {
        self.map(|b| !b)
    }

    pub fn and(&self, o: &Mask) -> Mask {
        self.zip_map(o, |a, b| a && b)
    }

    pub fn or(&self, o: &Mask) -> Mask {
        self.zip_map(o, |a, b| a || b)
    }

    pub fn and_not(&self, o: &Mask) -> Mask {
        self.zip_map(o, |a, b| a && !b)
    }

    pub fn to_f32(&self) -> Plane<f32> {
        self.map(|b| if b { 1.0 } else { 0.0 })
    }
}
