use parking_lot::{Condvar, Mutex};

/// Lock-free-execution object pool for ONNX Runtime `Session`s.
/// Allows N background workers to run truly concurrent ONNX inferences without fighting over 1 Mutex!
pub struct SessionPool<T> {
    items: Mutex<Vec<T>>,
    ready: Condvar,
}

pub struct PooledGuard<'a, T> {
    pool: &'a SessionPool<T>,
    item: Option<T>,
}

impl<T> SessionPool<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self {
            items: Mutex::new(items),
            ready: Condvar::new(),
        }
    }

    pub fn acquire(&self) -> PooledGuard<'_, T> {
        let mut guard = self.items.lock();
        while guard.is_empty() {
            self.ready.wait(&mut guard);
        }
        let item = guard.pop().unwrap();
        PooledGuard {
            pool: self,
            item: Some(item),
        }
    }
}

impl<T> std::ops::Deref for PooledGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        self.item.as_ref().unwrap()
    }
}

impl<T> std::ops::DerefMut for PooledGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.item.as_mut().unwrap()
    }
}

impl<T> Drop for PooledGuard<'_, T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            let mut guard = self.pool.items.lock();
            guard.push(item);
            self.pool.ready.notify_one();
        }
    }
}
