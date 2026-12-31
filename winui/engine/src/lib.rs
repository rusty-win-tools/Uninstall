// Provide the model's non-window services without linking the classic UI.
extern crate self as pulse_ui;

#[path = r"..\..\..\src\inventory.rs"]
pub mod inventory;
#[path = r"..\..\..\src\leftovers.rs"]
pub mod leftovers;
#[path = r"..\..\..\src\model.rs"]
pub mod model;
#[path = r"..\..\..\src\registry.rs"]
pub mod registry;
pub mod store;
#[path = r"..\..\..\src\windows.rs"]
pub mod windows;
pub mod work;

pub use store::save;

pub struct TextFilter(String);

impl TextFilter {
    pub fn new(query: &str) -> Self {
        Self(query.trim().to_lowercase())
    }

    pub fn matches(&mut self, text: &str) -> bool {
        self.0.is_empty() || text.to_lowercase().contains(&self.0)
    }
}
