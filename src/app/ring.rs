use std::collections::VecDeque;

pub const MAX_ENTRIES: usize = 5000;

/// 최근 `MAX_ENTRIES`개만 보관한다.
pub struct Ring<T> {
    items: VecDeque<T>,
    dropped: usize,
}

impl<T> Default for Ring<T> {
    fn default() -> Self {
        Ring { items: VecDeque::new(), dropped: 0 }
    }
}

impl<T> Ring<T> {
    /// 자리를 만들려고 가장 오래된 항목을 버렸으면 `true`.
    pub fn push(&mut self, value: T) -> bool {
        let full = self.items.len() == MAX_ENTRIES;
        if full {
            self.items.pop_front();
            self.dropped += 1;
        }
        self.items.push_back(value);
        full
    }

    /// 지금까지 버린 항목 수. `first_id() + 위치`는 항목이 버려져도 바뀌지 않는 번호다.
    pub fn first_id(&self) -> usize {
        self.dropped
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.items.get(index)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.items.iter()
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.items.iter_mut()
    }

    pub fn clear(&mut self) {
        self.dropped += self.items.len();
        self.items.clear();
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
