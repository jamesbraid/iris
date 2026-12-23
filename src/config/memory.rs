//! What memory each machine takes, as data: the check of `banks` and the machine description both read [`MemoryRules`].

use super::{default_banks, MachineConfig, MachineProfile, MAX_BANKS};
use crate::cpu::parts::{self, Part};

/// The memory of a node board, or of the whole machine where it has one board. Sizes are in MB.
#[derive(Clone, Copy, Debug)]
pub struct MemoryRules {
    pub banks: usize,
    /// The sizes a populated bank can have.
    pub sizes: &'static [u32],
    /// What is fitted when `banks` is not set.
    pub default: &'static [u32],
    /// How many banks, from bank 0, are always populated.
    pub min_banks: usize,
    /// Whether an empty bank may come before a populated one.
    pub gaps: bool,
    /// No bank is larger than the one before it.
    pub largest_first: bool,
    /// Banks 2k and 2k+1, where both are populated, are the same size.
    pub equal_pairs: bool,
    /// The least total memory from so many processors up.
    pub min_total: &'static [(u8, u32)],
    /// Bank sizes a processor cannot be used with, and why.
    pub refused: &'static [(&'static Part, &'static [u32], &'static str)],
}

/// Filled from bank 0 with no other rule, as most machines are.
const FROM_BANK_0: MemoryRules =
    MemoryRules { banks: 4, sizes: &[], default: &[128, 128], min_banks: 1, gaps: false, largest_first: false, equal_pairs: false, min_total: &[], refused: &[] };

impl MachineProfile {
    pub fn memory_rules(self) -> MemoryRules {
        use MachineProfile as P;
        let rules = MemoryRules { banks: self.memory_banks(), sizes: &self.bank_sizes()[1..], ..FROM_BANK_0 };
        match self {
            P::IndyIp24 | P::Indigo2Ip22 | P::Indigo2Ip28 => MemoryRules { min_banks: 0, gaps: true, ..rules },
            // A bank is the kit in a DIMM pair, the largest in pair A.
            P::O2Ip32 => MemoryRules { largest_first: true, ..rules },
            P::OctaneIp30 => rules,
            P::Origin200Ip29 | P::Origin2000Ip27 | P::Onyx2Ip27 => MemoryRules {
                refused: &[(&parts::R10000_180, &[256], "the PROM disables 256 MB banks on the 180 MHz R10000 module (use 128 and 128, or the r12000 module)")],
                ..rules
            },
            P::FuelIp34 => MemoryRules { default: &[256, 256], min_banks: 2, ..rules },
            P::TezroIp53 => MemoryRules {
                default: &crate::ip53_machine::DEFAULT_BANKS_MIB,
                equal_pairs: true,
                min_total: crate::ip53_machine::MIN_MIB,
                ..rules
            },
            P::Origin3200Ip35 | P::Onyx3000Ip35 => MemoryRules { default: &[256, 256], equal_pairs: true, ..rules },
        }
    }
}

/// `64, 128 or 256`.
fn or_list(sizes: &[u32]) -> String {
    let (last, rest) = sizes.split_last().expect("a machine takes some size");
    match rest {
        [] => last.to_string(),
        _ => format!("{} or {last}", rest.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")),
    }
}

impl MemoryRules {
    /// Whether `banks`, from bank 0, can be fitted beside `cpus` processors of type `cpu`: the bank at fault, if one is, and why.
    pub fn check(&self, machine: MachineProfile, banks: &[u32], cpu: &Part, cpus: u8) -> Result<(), (Option<usize>, String)> {
        let label = machine.label();
        let populated = banks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        for (i, &mb) in banks.iter().enumerate().filter(|(_, &mb)| mb != 0) {
            if i >= self.banks {
                let hint = if machine == MachineProfile::OctaneIp30 { " (an entry is a bank of two DIMMs: eight 1 GB DIMMs are [2048, 2048, 2048, 2048])" } else { "" };
                return Err((Some(i), format!("bank{i} size {mb} MB: the {label} has {} memory banks, so banks beyond the {}th must be 0{hint}", self.banks, self.banks)));
            }
            if !self.sizes.contains(&mb) {
                let ip28 = !machine.ip28() && self.gaps && MachineProfile::Indigo2Ip28.bank_sizes().contains(&mb);
                let hint = if ip28 { "; the IP28 (machine.profile = indigo2_ip28) takes larger ones" } else { "" };
                return Err((Some(i), format!("bank{i} size {mb} MB is invalid for the {label} (valid: {}{hint})", or_list(self.sizes))));
            }
            if let Some((_, _, why)) = self.refused.iter().find(|(part, sizes, _)| *part == cpu && sizes.contains(&mb)) {
                return Err((Some(i), format!("bank{i} size {mb} MB: {why}")));
            }
        }
        let banks = &banks[..populated];
        if let Some(gap) = banks.iter().position(|&b| b == 0).filter(|_| !self.gaps) {
            return Err((Some(gap), format!("banks: bank {gap} is empty but a later bank is populated; fill the banks from 0")));
        }
        if populated < self.min_banks {
            return Err(match self.min_banks {
                1 => (Some(0), format!("banks: the {label} needs memory in bank 0")),
                n => (Some(populated), format!("banks: the {label} needs its first {n} banks populated, as banks = {:?}", self.default)),
            });
        }
        if let Some(i) = (1..populated).find(|&i| self.largest_first && banks[i] > banks[i - 1]) {
            return Err((Some(i), format!("banks: bank {i} ({} MB) is larger than the bank before it; the largest goes in bank 0", banks[i])));
        }
        if let Some(i) = (1..populated).step_by(2).find(|&i| self.equal_pairs && banks[i] != banks[i - 1]) {
            return Err((Some(i), format!("banks: banks {} and {i} are {} and {} MB; the two banks of a pair share one size", i - 1, banks[i - 1], banks[i])));
        }
        let total: u32 = banks.iter().sum();
        match self.min_total.iter().rev().find(|(from, _)| cpus >= *from) {
            Some((_, least)) if total < *least => Err((None, format!("banks: {total} MB of memory; {cpus} processor{} need at least {least} MB", if cpus == 1 { "" } else { "s" }))),
            _ => Ok(()),
        }
    }
}

impl MachineConfig {
    /// The memory of each node board from bank 0, empty banks at the end left out: `banks`, or the machine's own default when it
    /// was never set. A `banks` equal to the generic default is a choice, not "unset".
    pub fn memory(&self) -> Vec<u32> {
        if !self.banks_set && self.banks == default_banks() {
            return self.machine.profile.memory_rules().default.to_vec();
        }
        self.banks[..self.banks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)].to_vec()
    }

    pub(super) fn check_memory(&self) -> Result<(), (Option<usize>, String)> {
        // `composition` checks each listed node board's, with the processor it has.
        if !self.modules.is_empty() {
            return Ok(());
        }
        let p = self.machine.profile;
        p.memory_rules().check(p, &self.memory(), self.cpu(), self.machine.cpus())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default is accepted with the default processors on every machine. On the O2, Tezro, Origin 3200 and Onyx 3000, whose
    /// memory controllers check their banks, the rules accept what those do, with the default processor.
    #[test]
    fn what_the_rules_accept_the_memory_models_build() {
        for p in MachineProfile::EVERY {
            let rules = p.memory_rules();
            assert!(rules.banks <= MAX_BANKS && rules.default.len() <= rules.banks, "{p:?}");
            let default_cpus = super::super::MachineSection { profile: p, ..Default::default() }.cpus();
            assert_eq!(rules.check(p, rules.default, p.cpus()[0], default_cpus), Ok(()), "{p:?}");
            let choices = [&[0], rules.sizes].concat();
            // Four banks are enough to break every rule; the rest repeat them.
            let n = rules.banks.min(4);
            for code in 0..choices.len().pow(n as u32) {
                let banks: Vec<u32> = (0..n).map(|i| choices[code / choices.len().pow(i as u32) % choices.len()]).collect();
                let banks = &banks[..banks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)];
                for cpus in [1, 2, 4] {
                    let ok = rules.check(p, banks, p.cpus()[0], cpus).is_ok();
                    let model = match p {
                        MachineProfile::O2Ip32 => crate::dev::crime_mem::check_kits(banks),
                        MachineProfile::TezroIp53 => crate::ip53_machine::check_banks(banks).and_then(|_| crate::ip53_machine::check_banks_for_cpus(banks, cpus.into())),
                        MachineProfile::Origin3200Ip35 | MachineProfile::Onyx3000Ip35 => crate::dev::bedrock::check_banks(banks),
                        _ => continue,
                    };
                    assert_eq!(ok, model.is_ok(), "{p:?} {banks:?} with {cpus}: {model:?}");
                }
            }
        }
    }

    /// The first bank at fault is named, and a size that only some processor takes is refused with that processor.
    #[test]
    fn a_refusal_names_the_bank() {
        let bank = |p: MachineProfile, banks: &[u32], cpu: &Part| p.memory_rules().check(p, banks, cpu, 1).map_err(|e| e.0);
        let p = MachineProfile::Origin2000Ip27;
        assert_eq!(bank(p, &[128, 256], &parts::R10000_180), Err(Some(1)));
        assert_eq!(bank(p, &[128, 256], &parts::R12000_270), Ok(()));
        assert_eq!(bank(p, &[128, 0, 128], &parts::R12000_270), Err(Some(1)));
        assert_eq!(bank(p, &[], &parts::R12000_270), Err(Some(0)));
        assert_eq!(bank(MachineProfile::IndyIp24, &[0, 32], &parts::R4400_150), Ok(()));
    }
}
