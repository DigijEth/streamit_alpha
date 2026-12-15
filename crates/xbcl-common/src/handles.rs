//! The kernel handle table.
//!
//! Games hold small integer handles to threads, events, files and so on, and
//! pass them back to the kernel. Every Xbox generation does this the way
//! Windows NT does, so one table serves all of them: a console's kernel
//! layer maps its own function names and numbers onto these operations.
//!
//! Handles are multiples of 4, never 0 and never `0xFFFF_FFFF` (which games
//! treat as "invalid"), and a closed handle's number is not reused until the
//! table has handed out every number once, so a stale handle is caught
//! instead of silently pointing at a new object.

use std::collections::HashMap;

/// A handle value as a game sees it.
pub type Handle = u32;

/// What went wrong with a handle.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HandleError {
    #[error("not a valid handle")]
    Invalid,
    #[error("the handle is for a different kind of object")]
    WrongType,
    #[error("the handle table is full")]
    Full,
}

/// A table of kernel objects of type `T` (a console layer uses an enum of its
/// object kinds).
#[derive(Debug)]
pub struct HandleTable<T> {
    objects: HashMap<Handle, T>,
    next: Handle,
}

impl<T> Default for HandleTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

const FIRST: Handle = 4;
const LAST: Handle = 0x00FF_FFFC;

impl<T> HandleTable<T> {
    pub fn new() -> Self {
        Self { objects: HashMap::new(), next: FIRST }
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Stores `object` and returns its new handle.
    pub fn insert(&mut self, object: T) -> Result<Handle, HandleError> {
        for _ in 0..=(LAST / 4) {
            let candidate = self.next;
            self.next = if candidate >= LAST { FIRST } else { candidate + 4 };
            if !self.objects.contains_key(&candidate) {
                self.objects.insert(candidate, object);
                return Ok(candidate);
            }
        }
        Err(HandleError::Full)
    }

    pub fn get(&self, handle: Handle) -> Result<&T, HandleError> {
        self.objects.get(&handle).ok_or(HandleError::Invalid)
    }

    pub fn get_mut(&mut self, handle: Handle) -> Result<&mut T, HandleError> {
        self.objects.get_mut(&handle).ok_or(HandleError::Invalid)
    }

    /// Closes a handle and returns its object.
    pub fn close(&mut self, handle: Handle) -> Result<T, HandleError> {
        self.objects.remove(&handle).ok_or(HandleError::Invalid)
    }

    /// Looks up a handle and lets `pick` say whether it is the right kind of
    /// object; a console layer uses this to turn "an event handle" into the
    /// event, or [`HandleError::WrongType`].
    pub fn get_as<'a, U>(&'a self, handle: Handle, pick: impl FnOnce(&'a T) -> Option<&'a U>) -> Result<&'a U, HandleError> {
        pick(self.get(handle)?).ok_or(HandleError::WrongType)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Object {
        Event(bool),
        File(&'static str),
    }

    #[test]
    fn handles_are_multiples_of_four_and_never_zero() {
        let mut table = HandleTable::new();
        let a = table.insert(Object::Event(false)).unwrap();
        let b = table.insert(Object::File("a.bin")).unwrap();
        assert_eq!((a, b), (4, 8));
        assert!(a != 0 && a % 4 == 0 && b % 4 == 0);
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn lookup_close_and_stale_handles() {
        let mut table = HandleTable::new();
        let h = table.insert(Object::Event(true)).unwrap();
        assert_eq!(table.get(h), Ok(&Object::Event(true)));
        *table.get_mut(h).unwrap() = Object::Event(false);
        assert_eq!(table.close(h), Ok(Object::Event(false)));
        assert_eq!(table.get(h), Err(HandleError::Invalid), "closed");
        assert_eq!(table.close(h), Err(HandleError::Invalid), "closing twice");
        assert_eq!(table.get(0xFFFF_FFFF), Err(HandleError::Invalid));
        assert_eq!(table.get(0), Err(HandleError::Invalid));
    }

    #[test]
    fn a_closed_handle_number_is_not_reused_straight_away() {
        let mut table = HandleTable::new();
        let first = table.insert(Object::Event(false)).unwrap();
        table.close(first).unwrap();
        let second = table.insert(Object::Event(false)).unwrap();
        assert_ne!(first, second, "a stale handle must not point at a new object");
    }

    #[test]
    fn the_wrong_kind_of_handle_is_reported() {
        let mut table = HandleTable::new();
        let file = table.insert(Object::File("x")).unwrap();
        let as_event = table.get_as(file, |o| match o {
            Object::Event(e) => Some(e),
            _ => None,
        });
        assert_eq!(as_event, Err(HandleError::WrongType));
        let as_file = table.get_as(file, |o| match o {
            Object::File(f) => Some(f),
            _ => None,
        });
        assert_eq!(as_file, Ok(&"x"));
    }

    #[test]
    fn numbering_wraps_and_skips_handles_in_use() {
        let mut table = HandleTable::new();
        table.next = LAST;
        let last = table.insert(Object::Event(false)).unwrap();
        assert_eq!(last, LAST);
        // Wrapped to the start; the first free number is taken.
        let wrapped = table.insert(Object::Event(false)).unwrap();
        assert_eq!(wrapped, FIRST);
        table.next = FIRST; // pointing at a handle in use
        assert_eq!(table.insert(Object::Event(false)).unwrap(), FIRST + 4);
    }
}
