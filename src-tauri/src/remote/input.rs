//! Per-session ownership of native pressed inputs. Called only under input_gate.
use super::types::RemoteInput;
use anyhow::{ensure, Result};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum HeldInput {
    Key(String),
    Button(String),
}
impl HeldInput {
    fn event(&self, down: bool) -> RemoteInput {
        match self {
            Self::Key(code) => RemoteInput::Key {
                code: code.clone(),
                down,
            },
            Self::Button(button) => RemoteInput::PointerButton {
                button: button.clone(),
                down,
            },
        }
    }
}
#[derive(Default)]
pub(super) struct InputOwnership {
    owners: HashMap<HeldInput, HashSet<String>>,
}
impl InputOwnership {
    pub fn apply(&mut self, session: &str, input: &RemoteInput) -> Result<Vec<RemoteInput>> {
        input.validate()?;
        self.apply_for_platform(session, input, cfg!(target_os = "windows"))
    }
    fn apply_for_platform(
        &mut self,
        session: &str,
        input: &RemoteInput,
        windows: bool,
    ) -> Result<Vec<RemoteInput>> {
        let (held, down) = match input {
            RemoteInput::Key { code, down } => (
                HeldInput::Key(if windows && code == "NumpadEnter" {
                    "Enter".into()
                } else {
                    code.clone()
                }),
                *down,
            ),
            RemoteInput::PointerButton { button, down } => {
                (HeldInput::Button(button.clone()), *down)
            }
            RemoteInput::ReleaseAll => return Ok(self.release(session)),
            // Paste is expanded by the manager, never passed to native's global release.
            RemoteInput::Paste => anyhow::bail!("粘贴必须通过协作输入管理器"),
            _ => return Ok(vec![input.clone()]),
        };
        if down {
            let held_count = self
                .owners
                .values()
                .filter(|owners| owners.contains(session))
                .count();
            ensure!(
                held_count < 256
                    || self
                        .owners
                        .get(&held)
                        .is_some_and(|owners| owners.contains(session)),
                "同时按下的键过多"
            );
            let owners = self.owners.entry(held.clone()).or_default();
            let repeat =
                owners.contains(session) && owners.len() == 1 && matches!(held, HeldInput::Key(_));
            let first = owners.is_empty();
            owners.insert(session.into());
            Ok(if first || repeat {
                vec![held.event(true)]
            } else {
                vec![]
            })
        } else {
            let Some(owners) = self.owners.get_mut(&held) else {
                return Ok(vec![]);
            };
            if !owners.remove(session) || !owners.is_empty() {
                return Ok(vec![]);
            }
            self.owners.remove(&held);
            Ok(vec![held.event(false)])
        }
    }
    pub fn release(&mut self, session: &str) -> Vec<RemoteInput> {
        let mut releases = Vec::new();
        self.owners.retain(|held, owners| {
            if owners.remove(session) && owners.is_empty() {
                releases.push(held.event(false));
            }
            !owners.is_empty()
        });
        releases
    }
    pub fn has_other_owners(&self, session: &str) -> bool {
        self.owners
            .values()
            .any(|owners| owners.iter().any(|owner| owner != session))
    }
    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }
    pub fn clear(&mut self) {
        self.owners.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(down: bool) -> RemoteInput {
        RemoteInput::Key {
            code: "ShiftLeft".into(),
            down,
        }
    }
    #[test]
    fn windows_enter_aliases_share_one_native_hold() {
        let mut held = InputOwnership::default();
        let enter = RemoteInput::Key {
            code: "Enter".into(),
            down: true,
        };
        let numpad = RemoteInput::Key {
            code: "NumpadEnter".into(),
            down: true,
        };
        assert!(
            matches!(held.apply_for_platform("a", &enter, true).unwrap().as_slice(), [RemoteInput::Key { code, down: true }] if code == "Enter")
        );
        assert!(held
            .apply_for_platform("b", &numpad, true)
            .unwrap()
            .is_empty());
        assert!(held.release("a").is_empty());
        assert!(
            matches!(held.release("b").as_slice(), [RemoteInput::Key { code, down: false }] if code == "Enter")
        );
        // macOS uses different hardware codes for the two Enter keys.
        assert_eq!(
            held.apply_for_platform("a", &enter, false).unwrap().len(),
            1
        );
        assert_eq!(
            held.apply_for_platform("b", &numpad, false).unwrap().len(),
            1
        );
    }
    #[test]
    fn invalid_keys_never_acquire_ownership() {
        let mut held = InputOwnership::default();
        assert!(held
            .apply(
                "a",
                &RemoteInput::Key {
                    code: "Bogus".into(),
                    down: true
                }
            )
            .is_err());
        assert!(held.release("a").is_empty());
    }
    #[test]
    fn only_last_owner_releases_a_shared_key() {
        let mut held = InputOwnership::default();
        assert_eq!(held.apply("a", &key(true)).unwrap().len(), 1);
        assert!(held.apply("b", &key(true)).unwrap().is_empty());
        assert!(held.apply("a", &key(true)).unwrap().is_empty());
        assert!(held.release("a").is_empty());
        assert!(held.apply("a", &key(false)).unwrap().is_empty());
        assert!(matches!(
            held.release("b").as_slice(),
            [RemoteInput::Key { down: false, .. }]
        ));
    }
    #[test]
    fn unowned_release_and_disconnect_do_not_interrupt_a_drag() {
        let mut held = InputOwnership::default();
        let down = RemoteInput::PointerButton {
            button: "left".into(),
            down: true,
        };
        let up = RemoteInput::PointerButton {
            button: "left".into(),
            down: false,
        };
        assert_eq!(held.apply("a", &down).unwrap().len(), 1);
        assert!(held.apply("b", &up).unwrap().is_empty());
        assert!(held.release("b").is_empty());
        assert!(held.has_other_owners("b"));
        assert!(!held.has_other_owners("a"));
        assert_eq!(held.apply("a", &up).unwrap().len(), 1);
        assert!(held.apply("a", &up).unwrap().is_empty());
    }
    #[test]
    fn repeats_do_not_add_owners_and_all_releases_are_bounded() {
        let mut held = InputOwnership::default();
        for _ in 0..1000 {
            assert_eq!(held.apply("a", &key(true)).unwrap().len(), 1);
        }
        assert_eq!(held.release("a").len(), 1);
        assert!(held.release("a").is_empty());
    }
}
