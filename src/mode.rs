//! A session's mode: personal, work, or either of them without recording.
//!
//! The mode belongs to the session, never to a folder: the user chooses it
//! for the session they are in, and the next one starts personal again.
//! Here only the types and their spelling; the store decides a session's
//! mode (`Store::mode_of`) and switches it (`Store::set_session_mode`).

/// Which memories a session is shown and how what it saves is labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Sees every memory; saves under the store's own label, as always.
    Personal,
    /// Sees only work memories and the pinned rules; saves `work:<name>`.
    Work,
}

/// A session's mode as the store holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMode {
    pub mode: Mode,
    /// Whether anything from the session is kept. `off` reads as before and
    /// keeps nothing.
    pub record: bool,
}

/// What the user chose: `/delias:<x>`, `delias <x>`, the `session_mode`
/// tool, `delias session <x>`, or `DELIAS_MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Personal,
    Work,
    Off,
}

/// Who is asking: the session, when the caller knows it, and the mode its
/// environment asks for (`DELIAS_MODE`, sent as `X-Delias-Mode`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Who {
    pub session: Option<String>,
    pub hint: Option<Choice>,
}

/// Meta, per session: its mode, once one was chosen. `session_mode:<id>`.
pub const SESSION_MODE: &str = "session_mode:";
/// Meta: when a mode was first chosen in this store.
pub const MODES_USED: &str = "modes_used";
/// The headers that carry `Who` to the daemon.
pub const SESSION_HEADER: &str = "x-delias-session";
pub const MODE_HEADER: &str = "x-delias-mode";

impl SessionMode {
    /// A session nobody chose a mode for: what every session was before.
    pub const DEFAULT: SessionMode = SessionMode {
        mode: Mode::Personal,
        record: true,
    };

    /// What a session in this mode becomes when the user chooses `choice`:
    /// `off` keeps what it sees and stops recording; the other two set what
    /// it sees and record again.
    pub fn after(self, choice: Choice) -> SessionMode {
        match choice {
            Choice::Personal => SessionMode::DEFAULT,
            Choice::Work => SessionMode {
                mode: Mode::Work,
                record: true,
            },
            Choice::Off => SessionMode {
                record: false,
                ..self
            },
        }
    }

    /// As `session_mode:<id>` holds it.
    pub fn stored(self) -> &'static str {
        match (self.mode, self.record) {
            (Mode::Personal, true) => "personal",
            (Mode::Work, true) => "work",
            (Mode::Personal, false) => "personal off",
            (Mode::Work, false) => "work off",
        }
    }

    pub fn from_stored(value: &str) -> Option<SessionMode> {
        [Choice::Personal, Choice::Work]
            .into_iter()
            .flat_map(|c| {
                [
                    Self::DEFAULT.after(c),
                    Self::DEFAULT.after(c).after(Choice::Off),
                ]
            })
            .find(|m| m.stored() == value)
    }

    /// The line that tells the user which mode the session is in.
    pub fn line(self) -> &'static str {
        match (self.mode, self.record) {
            (_, false) => "Delias: no-record session (reads memory, keeps nothing)",
            (Mode::Personal, true) => "Delias: personal session",
            (Mode::Work, true) => "Delias: work session",
        }
    }
}

impl Choice {
    /// `personal`, `work` or `off`, in any case and with spaces around.
    pub fn parse(word: &str) -> Option<Choice> {
        match word.trim().to_ascii_lowercase().as_str() {
            "personal" => Some(Choice::Personal),
            "work" => Some(Choice::Work),
            "off" => Some(Choice::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Choice::Personal => "personal",
            Choice::Work => "work",
            Choice::Off => "off",
        }
    }

    /// `DELIAS_MODE`, when it names a mode.
    pub fn from_env() -> Option<Choice> {
        crate::config::var("DELIAS_MODE")
            .ok()
            .as_deref()
            .and_then(Choice::parse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_reads_back_as_it_was_stored() {
        let all = [Choice::Personal, Choice::Work].map(|c| SessionMode::DEFAULT.after(c));
        for m in all.into_iter().chain(all.map(|m| m.after(Choice::Off))) {
            assert_eq!(SessionMode::from_stored(m.stored()), Some(m));
        }
        assert_eq!(SessionMode::from_stored("off"), None);
    }

    #[test]
    fn off_keeps_what_the_session_sees_and_the_others_record_again() {
        let work_off = SessionMode::DEFAULT.after(Choice::Work).after(Choice::Off);
        assert_eq!((work_off.mode, work_off.record), (Mode::Work, false));
        assert_eq!(
            work_off.after(Choice::Personal),
            SessionMode::DEFAULT,
            "personal records again"
        );
        assert_eq!(SessionMode::DEFAULT.after(Choice::Off).mode, Mode::Personal);
    }

    #[test]
    fn a_choice_is_one_of_three_words() {
        assert_eq!(Choice::parse(" Work "), Some(Choice::Work));
        assert_eq!(Choice::parse("OFF"), Some(Choice::Off));
        assert_eq!(Choice::parse("private"), None);
        assert_eq!(Choice::parse(""), None);
    }
}
