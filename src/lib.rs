// SPDX-License-Identifier: Apache-2.0
//! `vyges-pdn` — power distribution network generation.
//!
//! A design needs power everywhere, delivered as a mesh of wide metal laid over the whole die and
//! stitched together with vias. This engine builds that mesh.
//!
//! - **[`nets`]** — which nets a component builds for, and in what order. Not cosmetic: the order
//!   decides which net gets the innermost ring, so getting it backwards produces a grid that is
//!   geometrically perfect and electrically inverted.
//! - **[`rings`]** — the loop of wide metal around the core, one ring per net, each further out
//!   than the last. Everything else connects *to* it, so a ring that differs makes every later
//!   comparison meaningless.
//! - **[`straps`]** — the repeating stripes that carry power across the die, one per net at each
//!   step of a pitch. The bulk of a grid by area and by shape count.
//! - **[`orient`]** — placing a macro's geometry where its instance sits. A macro grid is stated
//!   against the macro as drawn, so on a mirrored instance the straps step from the other edge and
//!   the ring offsets follow the edges they face once placed.
//! - **[`followpins`]** — the rails along every standard-cell row. Not laid on a pitch of their
//!   own: the rows decide where they go, and they take their width from the cells themselves.
//! - **[`grid`]** — the order the components of a grid are built in, the one retry a component
//!   that produced nothing is given, and the refinement loop. Sequence only, behind a trait, so it
//!   can be tested without any geometry.
//! - **[`shapes`]** — merging shapes and cutting them around obstructions.
//! - **[`vias`]** — where the vias go: finding the candidates and thinning them. The order the
//!   candidates are thrown away in is what decides the answer, because each removal changes what
//!   the next test sees.
//! - **[`viagen`]** — which via to build there. Two preference orders that look alike, are spelled
//!   alike, and run in opposite directions: enclosures pick the smallest, generators the largest.
//! - **[`techvia`]** — vias the technology already declares, fitted to a crossing with the same
//!   row, column and enclosure machinery as a generated via.
//! - **[`validate`]** — the checks a component's stated dimensions must pass to be accepted at
//!   all. Run when the component is declared rather than when the grid is built, and the FIRST
//!   rule to fire is the whole answer.
//! - **[`trim`]** — pulling each shape back to what actually connects to it, and removing what does
//!   not. Runs after the vias and cannot be decided before them.
//!
//! Nothing in this module reads a database; the binary does that and hands values in. That split
//! is what lets the geometry be tested without a design.

// The crate's own name inside it: the command-line entry ([`cli_main`]) is built into the
// library too, and its `vyges_pdn::…` paths resolve here.
extern crate self as vyges_pdn;
pub mod channels;
pub mod followpins;
pub mod grid;
pub mod nets;
pub mod orient;
pub mod pads;
pub mod region;
pub mod report;
pub mod rings;
pub mod shapes;
pub mod split;
pub mod straps;
pub mod switches;
pub mod techvia;
pub mod trim;
pub mod validate;
pub mod viagen;
pub mod vias;

/// The verdict word for a run that emitted `shapes` pieces of metal.
///
/// 🔑 **A pass word asserts that work was DONE; if none was, do not say it.** The descriptor's
/// assertion reads `status == "generated"`, so a run that laid no metal at all would otherwise
/// pass a gate having built no grid. ⚠️ The failure this guards is not exotic input but **an
/// option that fails to arrive**: an untranslated `--stripe` or `--ring` does not error, it
/// silently contributes nothing. That mechanism hid four `tap` cases behind `-halo_width_x` and
/// cost `ppl` a day on `set_slots_per_section`.
///
/// ⚠️ **`vacuous` is not an error.** A caller may legitimately ask for a grid a design cannot
/// take. The count is in the report; the caller reads it and decides.
///
/// ℹ️ `vacuous` is reserved across every engine in this suite, so one word means the same thing
/// everywhere: the run produced no work, and the declared assertion must not pass.
pub fn settle_status(shapes: usize) -> &'static str {
    if shapes == 0 {
        return "vacuous";
    }
    "generated"
}

#[cfg(test)]
mod settle_status_tests {
    use super::settle_status;

    #[test]
    fn a_run_that_emitted_no_metal_is_not_reported_as_generated() {
        assert_eq!(settle_status(0), "vacuous");
        assert_eq!(settle_status(1), "generated");
    }
}

/// The verdict word for a `global-connect` run that made `connected` connections.
///
/// 🔑 **Same reserved word, different pass word.** `generate`'s is `generated`; this command's is
/// `applied`, and the rule is identical — a pass word asserts that work was DONE, so a run that
/// connected nothing must not say it.
///
/// ⛔ **The failure this guards is an option that fails to ARRIVE, not exotic input.** Measured
/// 2026-09-02 by the `io-ring.sh` flow: four `--connect` rules whose instance pattern was empty
/// matched nothing, and the report read `"status": "applied"`, `connections: 0`, `rules: 4`, no
/// warning, exit 0. The next command then failed with `no net named DVSS` — three steps later,
/// where the cause was no longer visible. The same mechanism hid four `tap` cases behind
/// `-halo_width_x` and cost `ppl` a day on `set_slots_per_section`.
///
/// ⚠️ **`vacuous` is not an error, and this one is not even unusual.** A design whose pins are
/// already on the right nets legitimately connects nothing on a second run — upstream's own
/// `_dbBlock::globalConnect` skips an iterm already on the target net (`dbBlock.cpp`) and reports
/// `0 connections made` without complaint. So the exit status stays 0 and the log line is
/// unchanged; what changes is that the envelope stops claiming a transformation happened.
///
/// ⛔ **Do not "fix" this by warning instead.** Upstream warns only when there are NO rules
/// (`ODB-378`) or an instance is do-not-touch (`ODB-383`); it says nothing when rules match
/// nothing. Adding a warning would be a divergence in the log the correlation harness compares.
pub fn connect_status(connected: usize) -> &'static str {
    if connected == 0 {
        return "vacuous";
    }
    "applied"
}

#[cfg(test)]
mod connect_status_tests {
    use super::connect_status;

    #[test]
    fn rules_that_matched_nothing_are_not_reported_as_applied() {
        // The exact shape the flow hit: four rules in, zero connections out.
        assert_eq!(connect_status(0), "vacuous");
        assert_eq!(connect_status(1), "applied");
    }
}

/// This crate's version, as Cargo knows it — the single number the whole suite is released on.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The copyright line `--version` prints.
pub const COPYRIGHT: &str = "© 2026 Vyges. All Rights Reserved.  https://vyges.com";

/// `(xlo, ylo, xhi, yhi)`, in database units, as odb spells a rectangle.
pub type Rect = (i32, i32, i32, i32);

/// A routing layer's preferred direction, as the technology declares it.
///
/// ⚠️ `None` is a real value and not a missing one — a layer may legitimately declare no preferred
/// direction, and the rules here test *against* `Horizontal` rather than *for* `Vertical`, so an
/// undirected layer follows the same path a vertical one does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Horizontal,
    Vertical,
    None,
}

/// Compile a global-connection pattern with **full-match** semantics.
///
/// ⛔ **`std::regex_match` (upstream) matches the WHOLE string; Rust's `Regex::is_match` is a
/// SEARCH.** `_dbGlobalConnect::appliesTo` is `std::regex_match(inst->getConstName(), inst_regex_)`
/// and the pin mapping is the same, so an unanchored port here silently widens every rule: a rule
/// written for the instance `u_cpu` would also claim `u_cpu_reset` and `top/u_cpu2`, connecting
/// supply pins the rule never named. Anchoring is the transcription, not a convenience.
///
/// ⚠️ The pattern is wrapped in a NON-capturing group before anchoring. Without it, a top-level
/// alternation binds wrongly: `^a|b$` is "starts with a, or ends with b", which is not `a|b`.
pub fn full_match_regex(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::Regex::new(&format!("^(?:{pattern})$"))
}

#[cfg(test)]
mod global_connect_tests {
    use super::full_match_regex;

    #[test]
    fn a_pattern_matches_the_whole_name_not_a_substring() {
        let re = full_match_regex("u_cpu").unwrap();
        assert!(re.is_match("u_cpu"));
        assert!(!re.is_match("u_cpu_reset"), "a search would claim this instance too");
        assert!(!re.is_match("top/u_cpu"), "and this one");
    }

    #[test]
    fn the_patterns_a_pdn_config_actually_uses_still_behave() {
        // Nangate45.pdn.tcl: -inst_pattern {.*} -pin_pattern {^VDD$}
        assert!(full_match_regex(".*").unwrap().is_match("anything/at/all"));
        let vdd = full_match_regex("^VDD$").unwrap();
        assert!(vdd.is_match("VDD"));
        assert!(!vdd.is_match("VDDPE"), "the config keeps these as separate rules on purpose");
    }

    #[test]
    fn an_alternation_is_grouped_before_it_is_anchored() {
        // ⛔ Without the non-capturing group this reads as ^a | b$ and matches "abc" and "xb".
        let re = full_match_regex("VDD|VSS").unwrap();
        assert!(re.is_match("VDD") && re.is_match("VSS"));
        assert!(!re.is_match("VDDX"), "^a|b$ would have accepted this");
        assert!(!re.is_match("XVSS"));
    }
}

/// The `vyges-pdn` command-line entry (the binary's `main`), built into the library too so a
/// suite binary can link every engine and run the one it is invoked as.
#[cfg(feature = "suite")]
#[doc(hidden)]
#[path = "main.rs"]
pub mod cli_main;

// The suite's `engine!` macro calls `cli_main::main` from outside this crate, so it must stay
// `pub`. Naming it here makes a private `main` fail THIS crate's `--features suite` build
// (E0603), not only the suite's release build that links every engine.
#[cfg(feature = "suite")]
const _: fn() -> std::process::ExitCode = cli_main::main;
#[cfg(feature = "suite")]
const _: fn(&[String]) -> std::process::ExitCode = cli_main::run;
