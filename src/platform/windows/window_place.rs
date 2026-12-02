//! Windows lets a program read and set its window's place.

pub fn session() -> crate::lock_location::Session {
    crate::lock_location::Session::Places
}

pub fn primary_button_down() -> bool {
    let (swapped, left, right) = super::keys::mouse_buttons();
    if swapped { right } else { left }
}
