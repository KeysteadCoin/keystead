//! Agreement among several untrusted answers (ADR 0060, 0091): what the
//! wallet shows from other chains' servers is what at least `need` of them
//! said, and any that said otherwise is reported, never silently dropped.

/// The outcome of [`quorum`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Quorum<T> {
    /// `votes` answers (at least the number needed) gave `value`.
    /// `dissent`: another answer differed.
    Agreed {
        value: T,
        votes: usize,
        dissent: bool,
    },
    /// No value was given by enough answers. `answers`: how many came.
    NoQuorum { answers: usize, dissent: bool },
}

impl<T> Quorum<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Quorum::Agreed { value, .. } => Some(value),
            Quorum::NoQuorum { .. } => None,
        }
    }

    /// Some answer differed from another.
    pub fn dissent(&self) -> bool {
        match self {
            Quorum::Agreed { dissent, .. } | Quorum::NoQuorum { dissent, .. } => *dissent,
        }
    }
}

/// The value at least `need` of `answers` gave (the most-given one; on a
/// tie, the first given). `need` is at least 1.
pub fn quorum<T: Eq + Clone>(answers: &[T], need: usize) -> Quorum<T> {
    let need = need.max(1);
    let mut best: Option<(&T, usize)> = None;
    for a in answers {
        let votes = answers.iter().filter(|b| *b == a).count();
        if best.is_none_or(|(_, v)| votes > v) {
            best = Some((a, votes));
        }
    }
    let dissent = best.is_some_and(|(_, votes)| votes < answers.len());
    match best {
        Some((value, votes)) if votes >= need => Quorum::Agreed {
            value: value.clone(),
            votes,
            dissent,
        },
        _ => Quorum::NoQuorum {
            answers: answers.len(),
            dissent,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_of_three_agree_and_dissent_is_reported() {
        assert_eq!(
            quorum(&[5, 5, 5], 2),
            Quorum::Agreed {
                value: 5,
                votes: 3,
                dissent: false
            }
        );
        assert_eq!(
            quorum(&[5, 7, 5], 2),
            Quorum::Agreed {
                value: 5,
                votes: 2,
                dissent: true
            }
        );
        assert_eq!(
            quorum(&[5, 7, 9], 2),
            Quorum::NoQuorum {
                answers: 3,
                dissent: true
            }
        );
        // Only one answered: not enough, and nothing differed.
        assert_eq!(
            quorum(&[5], 2),
            Quorum::NoQuorum {
                answers: 1,
                dissent: false
            }
        );
        assert_eq!(
            quorum::<u8>(&[], 2),
            Quorum::NoQuorum {
                answers: 0,
                dissent: false
            }
        );
        // The user's own node alone.
        assert_eq!(quorum(&[5], 1).value(), Some(&5));
        // A tie never passes for two when two are needed against two.
        assert!(quorum(&[1, 1, 2, 2], 3).value().is_none());
    }
}
