//! What one agent process has used: the latest cumulative usage of each of
//! its open tasks plus the sum of its ended ones, checked against its
//! manifest's token limit, and the quarters of that limit passed. Plain
//! data, no I/O. Must not know where reports come from.

use casca_proto::NodeId;
use casca_proto::manifest::Limits;
use casca_proto::methods::task::Usage;

/// Open tasks tracked per agent; the core allows far fewer. Past it the
/// oldest is counted as ended.
pub(crate) const MAX_TRACKED_TASKS: usize = 64;

#[derive(Debug, Default)]
pub(crate) struct UsageBook {
    /// In arrival order.
    open: Vec<(NodeId, Usage)>,
    ended: Usage,
    /// Quarters of the token limit passed and reported, 0 to 4.
    quarters: u8,
}

/// What a report changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recorded {
    /// A new quarter of the token limit was passed.
    pub(crate) quarter: bool,
    /// Over the token limit: why.
    pub(crate) over: Option<String>,
}

impl UsageBook {
    /// Record `usage`, cumulative for `task`; `ended` if it is the task's
    /// last report.
    pub(crate) fn record(
        &mut self,
        task: NodeId,
        usage: Usage,
        ended: bool,
        limits: &Limits,
    ) -> Recorded {
        self.open.retain(|(t, _)| *t != task);
        if ended {
            self.ended = Self::add(self.ended, usage);
        } else {
            if self.open.len() >= MAX_TRACKED_TASKS {
                let (_, oldest) = self.open.remove(0);
                self.ended = Self::add(self.ended, oldest);
            }
            self.open.push((task, usage));
        }
        let used = self.total().tokens();
        let Some(limit) = limits.tokens else {
            return Recorded {
                quarter: false,
                over: None,
            };
        };
        let reached =
            u8::try_from((u128::from(used) * 4 / u128::from(limit.max(1))).min(4)).unwrap_or(4);
        let quarter = reached > self.quarters;
        self.quarters = self.quarters.max(reached);
        let over = (used > limit).then(|| format!("used {used} tokens of a limit of {limit}"));
        Recorded { quarter, over }
    }

    pub(crate) fn total(&self) -> Usage {
        self.open
            .iter()
            .fold(self.ended, |sum, (_, usage)| Self::add(sum, *usage))
    }

    /// Counts add up; the context fields are the latest seen.
    fn add(a: Usage, b: Usage) -> Usage {
        Usage {
            tokens_in: a.tokens_in.saturating_add(b.tokens_in),
            tokens_out: a.tokens_out.saturating_add(b.tokens_out),
            cached: a.cached.saturating_add(b.cached),
            context_used: if b.context_limit > 0 {
                b.context_used
            } else {
                a.context_used
            },
            context_limit: a.context_limit.max(b.context_limit),
            cost_usd: a.cost_usd + b.cost_usd,
            unknown: a.unknown.either(b.unknown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(n: u32) -> NodeId {
        format!("task/{n}").parse().unwrap()
    }

    fn tokens(tokens_in: u64) -> Usage {
        Usage {
            tokens_in,
            ..Usage::default()
        }
    }

    #[test]
    fn usage_sums_the_latest_of_each_task_and_marks_quarters_and_the_limit() {
        let limits = Limits {
            wall_ms: None,
            tokens: Some(100),
        };
        let mut book = UsageBook::default();
        let r = book.record(task(1), tokens(10), false, &limits);
        assert_eq!((r.quarter, r.over), (false, None));
        // Cumulative: the second report of task 1 replaces the first.
        let r = book.record(task(1), tokens(30), false, &limits);
        assert!(r.quarter);
        assert_eq!(book.total().tokens(), 30);
        assert!(
            book.record(task(2), tokens(20), false, &limits).quarter,
            "half"
        );
        let r = book.record(task(1), tokens(40), true, &limits);
        assert_eq!(book.total().tokens(), 60);
        assert!(!r.quarter);
        assert!(!book.record(task(2), tokens(24), false, &limits).quarter);
        let r = book.record(task(3), tokens(50), false, &limits);
        assert_eq!(r.over.as_deref(), Some("used 114 tokens of a limit of 100"));
        let unlimited = book.record(task(3), tokens(60), false, &Limits::default());
        assert_eq!(unlimited.over, None);
    }

    #[test]
    fn tracked_tasks_are_bounded_without_losing_counts() {
        let mut book = UsageBook::default();
        for n in 0..100 {
            book.record(task(n), tokens(1), false, &Limits::default());
        }
        assert_eq!(book.open.len(), MAX_TRACKED_TASKS);
        assert_eq!(book.total().tokens(), 100);
    }
}
