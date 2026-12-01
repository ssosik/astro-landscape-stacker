//! Sample storage that is either in memory or a memory-mapped scratch file.
//!
//! A mapped store is an unlinked temp file (it disappears with the process, even after a
//! crash). The bytes are the same either way, so results are identical; what changes is that
//! the OS can write the pages back and evict them under memory pressure instead of the process
//! being killed, and that frames and stacks can together exceed RAM.

use std::marker::PhantomData;
use std::path::Path;

use bytemuck::Pod;

pub enum Store<T: Pod> {
    Mem(Vec<T>),
    Map(memmap2::MmapMut, PhantomData<T>),
}

impl<T: Pod> Store<T> {
    /// A copy of `src`, mapped from a temp file in `scratch` if given.
    pub fn from_slice(src: &[T], scratch: Option<&Path>) -> std::io::Result<Self> {
        match scratch {
            None => Ok(Store::Mem(src.to_vec())),
            Some(_) => {
                let mut s = Self::zeroed(src.len(), scratch)?;
                s.copy_from_slice(src);
                Ok(s)
            }
        }
    }

    pub fn is_mapped(&self) -> bool {
        matches!(self, Store::Map(..))
    }

    /// `len` zeroed samples, mapped from a temp file in `scratch` if given.
    pub fn zeroed(len: usize, scratch: Option<&Path>) -> std::io::Result<Self> {
        match scratch {
            None => Ok(Store::Mem(vec![T::zeroed(); len])),
            Some(dir) => {
                let file = tempfile::tempfile_in(dir)?;
                file.set_len((len * size_of::<T>()) as u64)?;
                // SAFETY: the file is private to this process (unlinked) and never resized while
                // mapped
                let map = unsafe { memmap2::MmapMut::map_mut(&file)? };
                Ok(Store::Map(map, PhantomData))
            }
        }
    }
}

/// Cloning gives an in-memory copy.
impl<T: Pod> Clone for Store<T> {
    fn clone(&self) -> Self {
        Store::Mem(self.to_vec())
    }
}

impl<T: Pod> From<Vec<T>> for Store<T> {
    fn from(v: Vec<T>) -> Self {
        Store::Mem(v)
    }
}

impl<'a, T: Pod> IntoIterator for &'a Store<T> {
    type IntoIter = std::slice::Iter<'a, T>;

    type Item = &'a T;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Pod> IntoIterator for &'a mut Store<T> {
    type IntoIter = std::slice::IterMut<'a, T>;

    type Item = &'a mut T;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Pod + PartialEq> PartialEq for Store<T> {
    fn eq(&self, o: &Self) -> bool {
        self[..] == o[..]
    }
}

impl<T: Pod + PartialEq> PartialEq<Vec<T>> for Store<T> {
    fn eq(&self, o: &Vec<T>) -> bool {
        self[..] == o[..]
    }
}

impl<T: Pod> std::fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.is_mapped() { "mapped" } else { "memory" };
        write!(f, "Store({kind}, {} samples)", self.len())
    }
}

impl<T: Pod> std::ops::Deref for Store<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match self {
            Store::Mem(v) => v,
            Store::Map(m, _) => bytemuck::cast_slice(&m[..]),
        }
    }
}

impl<T: Pod> std::ops::DerefMut for Store<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match self {
            Store::Mem(v) => v,
            Store::Map(m, _) => bytemuck::cast_slice_mut(&mut m[..]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_store_reads_back_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let v: Vec<f32> = (0..1000).map(|i| i as f32 * 0.5).collect();
        let mut s = Store::from_slice(&v, Some(dir.path())).unwrap();
        assert!(s.is_mapped());
        assert_eq!(&s[..], &v[..]);
        s[3] = -1.0;
        assert_eq!(s[3], -1.0);
        assert_eq!(s.clone()[..], s[..]);
        // the temp file is unlinked: nothing is left in the folder
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
