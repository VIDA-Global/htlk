//! Request-local resource accounting, separate from symbol and record lowering.
use crate::{
    FrontendLimits,
    diagnostic::{Result, fail},
};

pub(super) struct FrontendBudget<'a> {
    limits: &'a FrontendLimits,
    work: usize,
    depth: usize,
    intermediate_bytes: usize,
}

impl<'a> FrontendBudget<'a> {
    pub fn new(limits: &'a FrontendLimits) -> Self {
        Self {
            limits,
            work: 0,
            depth: 0,
            intermediate_bytes: 0,
        }
    }

    pub fn charge(&mut self, amount: usize) -> Result<()> {
        self.work = self
            .work
            .checked_add(amount)
            .ok_or_else(|| fail("C_SOURCE_LIMIT", "work overflow"))?;
        if self.work > self.limits.max_work {
            return Err(fail("C_SOURCE_LIMIT", "frontend work limit exceeded"));
        }
        Ok(())
    }

    pub fn account(&mut self, bytes: usize) -> Result<()> {
        self.intermediate_bytes = self
            .intermediate_bytes
            .checked_add(bytes)
            .ok_or_else(|| fail("C_SOURCE_LIMIT", "intermediate size overflow"))?;
        if self.intermediate_bytes > self.limits.max_intermediate_bytes {
            return Err(fail(
                "C_SOURCE_LIMIT",
                "intermediate construction byte limit exceeded",
            ));
        }
        Ok(())
    }

    pub fn enter(&mut self) -> Result<()> {
        self.charge(1)?;
        if self.depth >= self.limits.max_depth {
            return Err(fail("C_SOURCE_LIMIT", "resolution nesting limit exceeded"));
        }
        self.depth += 1;
        Ok(())
    }

    pub fn leave(&mut self) {
        self.depth -= 1;
    }
}

#[test]
fn work_and_storage_reject_overflow_even_at_the_largest_ceiling() {
    let limits = FrontendLimits {
        max_work: usize::MAX,
        max_intermediate_bytes: usize::MAX,
        ..Default::default()
    };
    let mut budget = FrontendBudget::new(&limits);
    budget.account(usize::MAX - 1).unwrap();
    budget.charge(1).unwrap();
    budget.account(1).unwrap();
    budget.charge(usize::MAX - 1).unwrap();
    assert_eq!(
        budget.charge(1).unwrap_err().diagnostics[0].code,
        "C_SOURCE_LIMIT"
    );
    assert_eq!(
        budget.account(1).unwrap_err().diagnostics[0].code,
        "C_SOURCE_LIMIT"
    );
}

#[test]
fn leaving_a_scope_restores_depth_but_does_not_refund_work() {
    let limits = FrontendLimits {
        max_depth: 1,
        max_work: 2,
        ..Default::default()
    };
    let mut budget = FrontendBudget::new(&limits);
    budget.enter().unwrap();
    budget.leave();
    budget.enter().unwrap();
    budget.leave();
    assert_eq!(
        budget.enter().unwrap_err().diagnostics[0].code,
        "C_SOURCE_LIMIT"
    );
    let mut nested = FrontendBudget::new(&limits);
    nested.enter().unwrap();
    assert_eq!(
        nested.enter().unwrap_err().diagnostics[0].code,
        "C_SOURCE_LIMIT"
    );
}
