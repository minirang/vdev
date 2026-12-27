use std::collections::VecDeque;

pub const MAX_ENTRIES: usize = 5000;

/// 최근 `MAX_ENTRIES`개만 보관한다.
pub struct Ring<T>(VecDeque<T>);

impl<T> Default for Ring<T> {
    fn default() -> Self {
        Ring(VecDeque::new())
    }
}

impl<T> Ring<T> {
    /// 자리를 만들려고 가장 오래된 항목을 버렸으면 `true`.
    pub fn push(&mut self, value: T) -> bool {
        let full = self.0.len() == MAX_ENTRIES;
        if full {
            self.0.pop_front();
        }
        self.0.push_back(value);
        full
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.0.get(index)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.0.iter()
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.0.iter_mut()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_oldest() {
        let mut ring = Ring::default();
        for n in 0..5000 {
            assert!(!ring.push(n));
        }
        assert!(ring.push(5000));
        assert_eq!((ring.len(), ring.get(0), ring.get(4999)), (5000, Some(&1), Some(&5000)));
    }
}
