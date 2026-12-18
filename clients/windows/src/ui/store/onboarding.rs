//! Onboarding flow state machine.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OnboardingStep {
    Agent = 0,
    Share = 1,
    Permissions = 2,
    Voice = 3,
    Practice = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingTab {
    Agent = 0,
    Permissions = 1,
    Voice = 2,
}

impl OnboardingTab {
    pub const ALL: [OnboardingTab; 3] = [OnboardingTab::Agent, OnboardingTab::Permissions, OnboardingTab::Voice];

    pub fn name(self) -> &'static str {
        match self {
            OnboardingTab::Agent => "Agent",
            OnboardingTab::Permissions => "Permissions",
            OnboardingTab::Voice => "Voice",
        }
    }

    pub fn number(self) -> usize {
        (self as usize) + 1
    }
}

impl OnboardingStep {
    pub const ALL: [OnboardingStep; 5] = [
        OnboardingStep::Agent,
        OnboardingStep::Share,
        OnboardingStep::Permissions,
        OnboardingStep::Voice,
        OnboardingStep::Practice,
    ];

    pub fn name(self) -> &'static str {
        match self {
            OnboardingStep::Agent => "Agent",
            OnboardingStep::Share => "What is sent",
            OnboardingStep::Permissions => "Permissions",
            OnboardingStep::Voice => "Voice",
            OnboardingStep::Practice => "Practice",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            OnboardingStep::Agent => "agent",
            OnboardingStep::Share => "share",
            OnboardingStep::Permissions => "permissions",
            OnboardingStep::Voice => "voice",
            OnboardingStep::Practice => "practice",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == k)
    }

    pub fn tab(self) -> Option<OnboardingTab> {
        match self {
            OnboardingStep::Agent | OnboardingStep::Share => Some(OnboardingTab::Agent),
            OnboardingStep::Permissions => Some(OnboardingTab::Permissions),
            OnboardingStep::Voice => Some(OnboardingTab::Voice),
            OnboardingStep::Practice => None,
        }
    }

    pub fn is_gate(self) -> bool {
        matches!(self, OnboardingStep::Share | OnboardingStep::Permissions)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnboardingFacts {
    pub consent_covered: bool,
    pub permissions_granted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingFlow {
    pub step: OnboardingStep,
    pub seen: BTreeSet<OnboardingStep>,
    pub finished: bool,
}

impl Default for OnboardingFlow {
    fn default() -> Self {
        Self::new(OnboardingStep::Agent)
    }
}

impl OnboardingFlow {
    pub fn new(step: OnboardingStep) -> Self {
        let mut seen = BTreeSet::new();
        seen.insert(step);
        OnboardingFlow {
            step,
            seen,
            finished: false,
        }
    }

    pub fn walked_to(target: OnboardingStep) -> Self {
        let mut f = Self::default();
        let facts = OnboardingFacts {
            consent_covered: true,
            permissions_granted: false,
        };
        while f.step < target && f.next(facts) {}
        f
    }

    pub fn can_go_back(&self) -> bool {
        self.step != OnboardingStep::Agent && !self.finished
    }

    pub fn can_skip(&self) -> bool {
        matches!(self.step, OnboardingStep::Agent | OnboardingStep::Voice) && !self.finished
    }

    pub fn can_continue(&self, f: OnboardingFacts) -> bool {
        if self.finished {
            return false;
        }
        match self.step {
            OnboardingStep::Share => f.consent_covered,
            OnboardingStep::Practice => self.can_finish(f),
            _ => true,
        }
    }

    pub fn may_send(&self, f: OnboardingFacts) -> bool {
        f.consent_covered && self.seen.contains(&OnboardingStep::Share) && self.step > OnboardingStep::Share
    }

    pub fn can_finish(&self, f: OnboardingFacts) -> bool {
        f.consent_covered
            && self.seen.contains(&OnboardingStep::Share)
            && self.seen.contains(&OnboardingStep::Permissions)
    }

    pub fn can_enter(&self, s: OnboardingStep, f: OnboardingFacts) -> bool {
        s <= OnboardingStep::Share || (f.consent_covered && self.seen.contains(&OnboardingStep::Share))
    }

    pub fn next(&mut self, f: OnboardingFacts) -> bool {
        if !self.can_continue(f) {
            return false;
        }
        let next_idx = (self.step as usize) + 1;
        if next_idx >= OnboardingStep::ALL.len() {
            self.finished = true;
            return true;
        }
        let mut n = OnboardingStep::ALL[next_idx];
        if !self.can_enter(n, f) {
            return false;
        }
        if n == OnboardingStep::Permissions && f.permissions_granted {
            self.seen.insert(OnboardingStep::Permissions);
            n = OnboardingStep::Voice;
        }
        self.step = n;
        self.seen.insert(n);
        true
    }

    pub fn back(&mut self) -> bool {
        if !self.can_go_back() {
            return false;
        }
        let prev = OnboardingStep::ALL[(self.step as usize) - 1];
        self.step = prev;
        self.seen.insert(prev);
        true
    }

    pub fn skip(&mut self, f: OnboardingFacts) -> bool {
        if !self.can_skip() {
            return false;
        }
        let target = OnboardingStep::ALL
            .into_iter()
            .find(|&s| s > self.step && s.is_gate())
            .unwrap_or(OnboardingStep::Practice);
        if !self.can_enter(target, f) {
            return false;
        }
        self.step = target;
        self.seen.insert(target);
        true
    }

    pub fn resume(saved: Option<&str>, f: OnboardingFacts) -> Self {
        let mut flow = Self::default();
        let Some(target) = saved.and_then(OnboardingStep::from_key) else {
            return flow;
        };
        while flow.step < target && flow.next(f) {}
        flow
    }
}
