use super::{WorkUnitPhase, WorkloadCompletion};

#[derive(Debug, Default, Clone, Copy)]
pub(super) enum DecoderRetention {
    #[default]
    Unused,
    Held,
    Decoded,
    Terminal,
}

impl DecoderRetention {
    pub(super) fn is_held(&self) -> bool {
        matches!(self, Self::Held)
    }

    pub(super) fn admit(
        &mut self,
        phase: WorkUnitPhase,
        starts_decoder: bool,
    ) -> Result<(), &'static str> {
        match (phase, starts_decoder, &*self) {
            (WorkUnitPhase::HdiffDecode, true, Self::Unused) => *self = Self::Held,
            (WorkUnitPhase::HdiffDecode, true, _) => {
                return Err("duplicate decoder retention acquire")
            }
            (WorkUnitPhase::HdiffDecode, false, Self::Held) => {}
            (WorkUnitPhase::HdiffDecode, false, _) => {
                return Err("decode continuation has no retained decoder")
            }
            (_, true, _) => return Err("non-decode work requested decoder retention"),
            (_, false, Self::Held) => {
                return Err("non-decode work while decoder retention is held")
            }
            (WorkUnitPhase::HdiffCommit, false, Self::Decoded) => *self = Self::Terminal,
            (_, false, Self::Decoded) => return Err("invalid HDiff commit continuation"),
            (WorkUnitPhase::HdiffCommit, false, _) => {
                return Err("HDiff commit without completed decoder ownership")
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        phase: WorkUnitPhase,
        completion: WorkloadCompletion,
        releases_decoder: bool,
    ) -> Result<(), &'static str> {
        if releases_decoder {
            if phase != WorkUnitPhase::HdiffDecode || !self.is_held() {
                return Err("decoder retention released without ownership");
            }
            *self = match completion {
                WorkloadCompletion::Continued => Self::Decoded,
                WorkloadCompletion::Failed | WorkloadCompletion::Cancelled => Self::Terminal,
                _ => return Err("invalid terminal completion for HDiff decode"),
            };
        } else if phase == WorkUnitPhase::HdiffDecode && completion != WorkloadCompletion::Continued
        {
            return Err("terminal decode must release decoder retention");
        }
        Ok(())
    }
}
