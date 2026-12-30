//! Tabs, dual-pane state, and back/forward/up navigation history.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    List,
    Columns,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub path: PathBuf,
    pub back: Vec<PathBuf>,
    pub forward: Vec<PathBuf>,
    pub view: ViewMode,
}

impl TabState {
    pub fn new(path: PathBuf) -> Self {
        Self { path, back: Vec::new(), forward: Vec::new(), view: ViewMode::List }
    }

    pub fn navigate(&mut self, next: PathBuf) {
        if next == self.path {
            return;
        }
        let prev = std::mem::replace(&mut self.path, next);
        self.back.push(prev);
        self.forward.clear();
    }

    pub fn go_back(&mut self) -> bool {
        let Some(prev) = self.back.pop() else { return false };
        let cur = std::mem::replace(&mut self.path, prev);
        self.forward.push(cur);
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward.pop() else { return false };
        let cur = std::mem::replace(&mut self.path, next);
        self.back.push(cur);
        true
    }

    pub fn go_up(&mut self) -> bool {
        let Some(parent) = self.path.parent().map(PathBuf::from) else { return false };
        if parent == self.path {
            return false;
        }
        self.navigate(parent);
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneState {
    pub tabs: Vec<TabState>,
    pub active: usize,
}

impl PaneState {
    pub fn new(initial: PathBuf) -> Self {
        Self { tabs: vec![TabState::new(initial)], active: 0 }
    }

    pub fn current(&self) -> &TabState {
        &self.tabs[self.active]
    }

    pub fn current_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active]
    }

    pub fn new_tab(&mut self, path: PathBuf) {
        self.tabs.push(TabState::new(path));
        self.active = self.tabs.len() - 1;
    }

    pub fn close_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return false;
        }
        self.tabs.remove(index);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        true
    }

    pub fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            self.active = (self.active + 1) % self.tabs.len();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTabs {
    pub left: PaneState,
    pub right: Option<PaneState>,
    pub right_focused: bool,
}

impl WorkspaceTabs {
    pub fn new(initial: PathBuf) -> Self {
        Self { left: PaneState::new(initial), right: None, right_focused: false }
    }

    pub fn toggle_split(&mut self) {
        if self.right.is_some() {
            self.right = None;
            self.right_focused = false;
        } else {
            let path = self.left.current().path.clone();
            self.right = Some(PaneState::new(path));
            self.right_focused = true;
        }
    }

    pub fn focus_other_pane(&mut self) {
        if self.right.is_some() {
            self.right_focused = !self.right_focused;
        }
    }

    pub fn active_pane(&self) -> &PaneState {
        if self.right_focused
            && let Some(r) = &self.right
        {
            r
        } else {
            &self.left
        }
    }

    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        if self.right_focused
            && let Some(r) = &mut self.right
        {
            r
        } else {
            &mut self.left
        }
    }

    pub fn other_pane_path(&self) -> Option<&PathBuf> {
        self.right.as_ref()?;
        if self.right_focused {
            Some(&self.left.current().path)
        } else {
            self.right.as_ref().map(|r| &r.current().path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_history_and_dual_pane() {
        let mut ws = WorkspaceTabs::new(PathBuf::from("/a/b"));
        ws.active_pane_mut().current_mut().navigate(PathBuf::from("/a/c"));
        assert!(ws.active_pane_mut().current_mut().go_back());
        assert_eq!(ws.active_pane().current().path, PathBuf::from("/a/b"));
        assert!(ws.active_pane_mut().current_mut().go_forward());
        assert_eq!(ws.active_pane().current().path, PathBuf::from("/a/c"));
        assert!(ws.active_pane_mut().current_mut().go_up());
        assert_eq!(ws.active_pane().current().path, PathBuf::from("/a"));

        ws.active_pane_mut().new_tab(PathBuf::from("/x"));
        assert_eq!(ws.active_pane().tabs.len(), 2);
        ws.active_pane_mut().next_tab();
        assert_eq!(ws.active_pane().active, 0);
        assert!(ws.active_pane_mut().close_tab(1));
        assert!(!ws.active_pane_mut().close_tab(0)); // last tab stays open

        ws.toggle_split();
        assert!(ws.other_pane_path().is_some());
        ws.focus_other_pane();
        assert!(!ws.right_focused);
    }
}
