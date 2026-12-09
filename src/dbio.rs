// SPDX-License-Identifier: Apache-2.0
//! Everything this binary reads out of the database, in one place.
//!
//! 🔑 **The library above is pure and stays that way** — every module in `vyges_pdn` states that
//! nothing in it touches a database, and that is what makes those rules testable without a
//! fixture. This module is the other side of that line: it is the only place a `Db` is queried,
//! and it holds no policy of its own beyond reading faithfully.
//!
//! It belongs to the binary, not the library: `lib.rs` does not declare it.

use vyges_opendb::Db;
use vyges_pdn::{followpins, validate, Direction, Rect};

/// Micron to database units. ⚠️ Rounded, not truncated: `0.93` at 2000 dbu is 1860 exactly, but a
/// value like `2.0005` truncates to one unit less and every shape built from it is off by one.
pub(crate) fn dbu(micron: &str, per_micron: f64) -> i32 {
    (micron.parse::<f64>().unwrap_or(0.0) * per_micron).round() as i32
}

/// Interior overlap, as the via/shape association uses it.
pub(crate) fn overlaps(a: Rect, b: Rect) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

pub(crate) fn direction_of(db: &Db, layer: &str) -> Direction {
    match db
        .layers_with_direction()
        .unwrap_or_default()
        .into_iter()
        .find(|(n, _)| n == layer)
        .map(|(_, d)| d)
        .unwrap_or_default()
        .as_str()
    {
        "HORIZONTAL" => Direction::Horizontal,
        "VERTICAL" => Direction::Vertical,
        _ => Direction::None,
    }
}

/// The width of a follow pin, from the standard cells — the reference's `determineWidth`.
pub(crate) fn followpin_width(db: &Db) -> Option<i32> {
    let mut boxes = Vec::new();
    for i in 0..db.num_masters().unwrap_or(0) {
        let Ok(master) = db.nth_master_name(i) else {
            continue;
        };
        let is_core = db.master_is_core(&master);
        for term in db.master_get_m_terms(&master) {
            let supply = matches!(
                db.mterm_get_sig_type(&master, &term).as_str(),
                "POWER" | "GROUND"
            );
            for (layer, _, y0, _, y1) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
                let name = db.layer_name_by_number(layer);
                let routing = db.layer_get_type(&name).unwrap_or_default() == "ROUTING";
                boxes.push((is_core, supply, routing, y1 - y0));
            }
        }
    }
    followpins::determine_width(&boxes)
}

/// **E8e** — `ViaGenerator::recheckConstraints(rect, bottom, check_enclosure)`: a via already
/// built is judged again on the METAL IT ENDED UP IN — a merged polygon on one face.
///
/// 🔑 **Minimum cuts first** (E8c: one face, at the merged width), then — only when the stack's
/// end via MOVED (OpenROAD #12566) — the face's BUILT enclosure against the cut layer's rules at
/// the merged rect's width (`checkMinEnclosure(bottom, !bottom)`): a width-conditioned rule the
/// concentric pad was too narrow to trigger can apply to the wider merged metal.
/// ⚠️ A generate rule's own enclosure stands in only where no cut-layer rule covers the face
/// (`default_enclosure_if_unruled`); a tech via's rules come alone.
pub(crate) fn recheck_constraints(
    db: &Db,
    rc: &vyges_pdn::viagen::Recheck,
    merged: Rect,
    bottom: bool,
    check_enclosure: bool,
    dir: Direction,
) -> bool {
    if !rc.passes(merged, bottom) {
        return false;
    }
    if !check_enclosure {
        return true;
    }
    let shared = if bottom { rc.shared.0 } else { rc.shared.1 };
    let mut rules = enclosure_candidates_with_swap(
        db, &rc.cut_layer, rc.cut, merged, dir, !bottom, None, rc.split, shared,
    );
    if let Some((b, t)) = rc.rule_enclosure {
        vyges_pdn::viagen::default_enclosure_if_unruled(&mut rules, if bottom { b } else { t });
    }
    vyges_pdn::viagen::enclosure_satisfies(if bottom { rc.built.0 } else { rc.built.1 }, &rules)
}

/// Every enclosure one side of a via could take.
///
/// ⚠️ **The rules' enclosures AND the generate rule's**, deduplicated — a technology may declare
/// both, and the choice is made across all of them rather than by preferring one source. Where
/// neither says anything the only candidate is zero, which is why some vias legitimately carry no
/// overhang at all.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enclosure_candidates_with_swap(
    db: &Db,
    cut_layer: &str,
    cut: (i32, i32),
    area: Rect,
    // ⚡ The layer's preferred direction, passed in rather than looked up: `direction_of`
    // walks every tech layer over FFI, and this runs twice per level per crossing.
    dir: Direction,
    above: bool,
    // ⚠️ **`None` means the rules alone.** A generate rule states its own enclosure and that is a
    // candidate like any other; a technology-declared via has none, and `getMinimumEnclosures`
    // asks for the rule-derived set only — the via's own margins are a floor applied afterwards,
    // never a candidate. Seeded either way, that seed fits more cuts than any real rule and so
    // always wins the selection.
    from_rule: Option<(i32, i32)>,
    // 🔑 **A split array reports a width of ZERO.** `ViaGenerator::getRectSize` opens with
    // `if (!only_real && isSplitCutArray()) return 0;`, so `getLowerWidth`/`getUpperWidth` — the
    // widths the enclosure rules are bucketed against — do not describe the shape at all. The
    // narrowest bucket therefore wins, which is the point: a split array is a single cut placed
    // many times and has no business claiming the enclosure a full-width array would earn.
    split: bool,
    // 🔑 **`getLowerWidth`/`getUpperWidth` are `max(the rect, the MERGED shape on that layer)`.**
    // Where a stack passes through a layer, the metal actually drawn there is the union of the pad
    // from the cut below and the pad from the cut above, and a width-conditioned tier is chosen
    // against that — it is what a DRC deck measures. `None` where nothing else lands on the layer.
    // ⚠️ **`getSharedLayerWidth` answers nothing for a split-cut array**, whose metal is separate
    // islands with no merged shape; `split` below already forces the width to zero for those.
    shared_width: Option<i32>,
) -> Vec<(vyges_pdn::viagen::Enclosure, bool)> {
    use vyges_pdn::viagen::{enclosure_from_rule, rect_direction, EncType, Enclosure};
    let rect_dir = rect_direction(area);
    // ⚠️ A generate rule's own enclosure is built by `Enclosure(dbTechViaLayerRule*, layer)`,
    // which calls `swap` — so it may be met in either orientation.
    let mut out: Vec<(Enclosure, bool)> = from_rule
        .map(|(x, y)| vec![(Enclosure { x, y }, true)])
        .unwrap_or_default();

    // 🔑 **A rule for another cut class is not this via's rule.** `getCutMinimumEnclosureRules`
    // opens with `if (!isCutClass(enc_rule->getCutClass())) continue;`, and ASAP7's cut layers
    // carry one rule per class — so ignoring the class admits other classes' ENDSIDE rules, which
    // state 0/0, fit more cuts than any real rule, and therefore win every selection.
    let classes = via_cut_classes(db, cut_layer);
    let mine = vyges_pdn::viagen::cut_class(&classes, cut).map(|c| c.name.clone());

    // ⚠️ **Rules are bucketed by minimum width and only ONE bucket is used** — the largest whose
    // width the shape meets. Taking every applicable rule mixes buckets that were never meant to
    // apply together.
    let mut buckets: std::collections::BTreeMap<i32, Vec<(Enclosure, bool)>> = Default::default();
    for i in 0..db.num_layer_get_tech_layer_cut_enclosure_rules(cut_layer) {
        if let Some(mine) = &mine {
            let rule_class = db.cutenclosurerule_get_cut_class(cut_layer, i);
            if !rule_class.is_empty() && &rule_class != mine {
                continue;
            }
        }
        // E11a (OpenROAD #12366): a rule that only holds with extra cuts or a neighbour is not a
        // standalone via's rule.
        if vyges_pdn::viagen::is_conditional_cut_enclosure_rule(
            db.cutenclosurerule_is_extra_cut_valid(cut_layer, i),
            db.cutenclosurerule_is_redundant_cut_valid(cut_layer, i),
            db.cutenclosurerule_is_parallel_valid(cut_layer, i),
            db.cutenclosurerule_is_concave_corners_valid(cut_layer, i),
        ) {
            continue;
        }
        let (is_above, is_below) = (
            db.cutenclosurerule_is_above(cut_layer, i),
            db.cutenclosurerule_is_below(cut_layer, i),
        );
        let (top, bot) = if !is_above && !is_below {
            (true, true)
        } else {
            (is_above, is_below)
        };
        if !((above && top) || (!above && bot)) {
            continue;
        }
        let kind = match db.cutenclosurerule_get_type(cut_layer, i).as_str() {
            "EOL" => EncType::Eol,
            "ENDSIDE" => EncType::EndSide,
            "HORZ_AND_VERT" => EncType::HorzAndVert,
            _ => EncType::Default,
        };
        let min_width = if db.cutenclosurerule_is_width_valid(cut_layer, i) {
            db.cutenclosurerule_get_min_width(cut_layer, i)
        } else {
            0
        };
        buckets
            .entry(min_width)
            .or_default()
            .push((
                enclosure_from_rule(
                    kind,
                    db.cutenclosurerule_get_first_overhang(cut_layer, i),
                    db.cutenclosurerule_get_second_overhang(cut_layer, i),
                    cut,
                    dir,
                    rect_dir,
                ),
                // Only a DEFAULT rule goes through `Enclosure::swap`; the others fix their axes.
                matches!(kind, EncType::Default),
            ));
    }
    // The widest bucket the shape qualifies for, walking ascending as the reference does.
    let shape_width = if split {
        0
    } else {
        ((area.2 - area.0).min(area.3 - area.1)).max(shared_width.unwrap_or(0))
    };
    if let Some((_, chosen)) = buckets
        .iter()
        .rfind(|(w, _)| **w <= shape_width)
    {
        out.extend(chosen.iter().copied());
    }
    let mut seen: Vec<(Enclosure, bool)> = Vec::new();
    for e in out {
        if !seen.iter().any(|(s, _)| *s == e.0) {
            seen.push(e);
        }
    }
    seen
}

/// The enclosure candidates alone, which is what the selection compares.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enclosure_candidates(
    db: &Db,
    cut_layer: &str,
    cut: (i32, i32),
    area: Rect,
    dir: Direction,
    above: bool,
    from_rule: Option<(i32, i32)>,
    split: bool,
    shared_width: Option<i32>,
) -> Vec<vyges_pdn::viagen::Enclosure> {
    enclosure_candidates_with_swap(
        db, cut_layer, cut, area, dir, above, from_rule, split, shared_width,
    )
        .into_iter()
        .map(|(e, _)| e)
        .collect()
}

/// The routing layers a via between two layers passes through, ends included.
///
/// ⚠️ Built from the technology's layer numbering, which interleaves routing and cut layers, so
/// both are walked and only the routing ones kept.
/// The cut layer between two adjacent routing layers.
///
/// ⚠️ **Derived from the technology, not named by the caller.** A connect statement names the two
/// routing layers and says nothing about the cut between them; requiring it on the command line
/// makes every caller restate what the layer numbering already knows — and a caller that omits it
/// builds no via at all, silently, because there is nothing to report.
pub(crate) fn cut_layer_between(db: &Db, lower: &str, upper: &str) -> Option<String> {
    let all: Vec<String> = db
        .layers_with_direction()
        .unwrap_or_default()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let idx = |n: &str| all.iter().position(|x| x == n);
    let (a, b) = (idx(lower)?, idx(upper)?);
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    all[lo + 1..hi]
        .iter()
        .find(|n| db.layer_get_type(n).unwrap_or_default() == "CUT")
        .cloned()
}

/// A layer's routing level: its 1-based position among the ROUTING layers alone.
///
/// Not its position among all layers — cut layers interleave with routing ones, so the two
/// numbers diverge from metal2 upwards, and the reference names every via after this one.
pub(crate) fn routing_level(db: &Db, layer: &str) -> i32 {
    let mut level = 0;
    for (name, _) in db.layers_with_direction().unwrap_or_default() {
        if db.layer_get_type(&name).unwrap_or_default() == "ROUTING" {
            level += 1;
            if name == layer {
                return level;
            }
        }
    }
    0
}

/// Every layer as `(name, number, routing_level, has_lef58_type)`, in number order.
pub(crate) fn layers_with_numbers(db: &Db) -> Vec<(String, i32, i32, bool)> {
    db.layers_with_direction()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let routing = db.layer_get_type(&name).unwrap_or_default() == "ROUTING";
            (name, i as i32, if routing { 1 } else { 0 }, false)
        })
        .collect()
}

pub(crate) fn layer_number(layers: &[(String, i32, i32, bool)], name: &str) -> i32 {
    layers
        .iter()
        .find(|(n, ..)| n == name)
        .map(|(_, i, ..)| *i)
        .unwrap_or(0)
}

/// The key a cut class is matched by: the class NAME on its CUT LAYER. A class name may be
/// declared on the cut layers both below and above a metal, and the two are different classes.
pub(crate) fn cut_class_key(cut_layer: &str, class: &str) -> String {
    format!("{cut_layer}/{class}")
}

/// **`TechLayer::getMinCutRules`** — the minimum-cut rules a ROUTING layer states.
///
/// The rule, paraphrased: LEF 5.4 `MINIMUMCUT` rules first, then LEF58 ones, in database order.
/// LEF names the side a via comes FROM, the rule names the side of the via this layer is on, so
/// FROMBELOW gives `above` and FROMABOVE gives `below`. A LEF58 rule with no CUTCLASS is one
/// classless rule; one with classes gives a rule per class for each adjacent cut layer that
/// declares the class (the lower one unless FROMABOVE, the upper one unless FROMBELOW, lower first).
///
/// Asked by `build()`'s candidate gate on both via paths (`viagen::passes_min_cuts`).
pub(crate) fn min_cut_rules(db: &Db, layer: &str) -> Vec<vyges_pdn::viagen::MinCutRule> {
    use vyges_pdn::viagen::MinCutRule;
    let mut rules = Vec::new();
    for i in 0..db.num_layer_get_min_cut_rules(layer) {
        rules.push(MinCutRule {
            width: db.v54mincutrule_get_minimum_cuts_width(layer, i) as i32,
            cuts: db.v54mincutrule_get_minimum_cuts_numcuts(layer, i) as i32,
            above: db.v54mincutrule_is_below_only(layer, i),
            below: db.v54mincutrule_is_above_only(layer, i),
            cut_class: None,
        });
    }
    let n58 = db.num_layer_get_tech_layer_min_cut_rules(layer);
    if n58 == 0 {
        return rules;
    }
    let names: Vec<String> = db.layers_with_direction().unwrap_or_default().into_iter().map(|(n, _)| n).collect();
    let at = names.iter().position(|n| n == layer);
    let neighbour = |d: isize| {
        at.and_then(|i| i.checked_add_signed(d)).and_then(|j| names.get(j)).cloned()
    };
    for i in 0..n58 {
        let (from_above, from_below) =
            (db.mincutrule_is_from_above(layer, i), db.mincutrule_is_from_below(layer, i));
        let (width, above, below) = (db.mincutrule_get_width(layer, i), from_below, from_above);
        let classes = db.mincutrule_cut_class_cuts(layer, i);
        if classes.is_empty() {
            rules.push(MinCutRule { width, cuts: db.mincutrule_get_num_cuts(layer, i), above, below, cut_class: None });
        }
        for (class, cuts) in classes {
            let lower = (!from_above).then(|| neighbour(-1)).flatten();
            let upper = (!from_below).then(|| neighbour(1)).flatten();
            for cut_layer in [lower, upper].into_iter().flatten() {
                if via_cut_classes(db, &cut_layer).iter().any(|c| c.name == class) {
                    rules.push(MinCutRule {
                        width,
                        cuts,
                        above,
                        below,
                        cut_class: Some(cut_class_key(&cut_layer, &class)),
                    });
                }
            }
        }
    }
    rules
}

/// The cut classes a cut layer declares.
pub(crate) fn via_cut_classes(db: &Db, cut_layer: &str) -> Vec<vyges_pdn::viagen::CutClass> {
    (0..db.layer_get_tech_layer_cut_class_rules(cut_layer).len())
        .map(|i| vyges_pdn::viagen::CutClass {
            name: db.cutclassrule_get_name(cut_layer, i),
            width: db.cutclassrule_get_width(cut_layer, i),
            // ⚠️ A rule with no stated length is square, and `None` is what says so — reading
            // `get_length` regardless returns 0 and matches a cut of zero height.
            length: db
                .cutclassrule_is_length_valid(cut_layer, i)
                .then(|| db.cutclassrule_get_length(cut_layer, i)),
        })
        .collect()
}

/// The LEF58 cut-spacing-table rules a cut layer states, for one cut class.
///
/// ⚠️ **A cut layer stating no `SPACING` of its own is not a layer with no spacing** — every ASAP7
/// cut layer is in that position, and its table is the only place a pitch comes from.
pub(crate) fn spacing_table_rules(
    db: &Db,
    cut_layer: &str,
    class: &str,
) -> Vec<vyges_pdn::techvia::SpacingTableRule> {
    (0..db.num_cut_spacing_table_rules(cut_layer).unwrap_or(0))
        .map(|i| vyges_pdn::techvia::SpacingTableRule {
            has_second_layer: !db
                .cutspacingtablerule_get_second_layer(cut_layer, i)
                .is_empty(),
            same_net: db.cutspacingtablerule_is_same_net(cut_layer, i),
            centre_and_edge: db
                .cut_spacing_table_is_center_and_edge(cut_layer, i, class)
                .unwrap_or(false),
            centre_to_centre: db
                .cut_spacing_table_is_center_to_center(cut_layer, i, class)
                .unwrap_or(false),
            max_spacing: db
                .cut_spacing_table_max_spacing(cut_layer, i, class)
                .unwrap_or(0),
            // ⚠️ Crossed: the x pitch is asked with the y side flag, because a cut's dx is its
            // SIDE when dx > dy.
            sided: (
                db.cut_spacing_table_spacing(cut_layer, i, class, false, false)
                    .unwrap_or(0),
                db.cut_spacing_table_spacing(cut_layer, i, class, true, true)
                    .unwrap_or(0),
            ),
        })
        .collect()
}

#[allow(clippy::type_complexity)]
type FixedVias = [(String, String, Vec<String>, Option<(i32, i32)>, Option<regex::Regex>)];

/// Does a tech via span exactly this level (`techViaContains`): bottom and top layers match.
fn tech_via_spans(db: &Db, name: &str, level: (&str, &str)) -> bool {
    db.tech_via_layer(name, "bottom").unwrap_or_default() == level.0
        && db.tech_via_layer(name, "top").unwrap_or_default() == level.1
}

/// Does one of this connect's `-fixed_vias` span exactly this level?
///
/// 🔑 (OpenROAD #12366) **A fixed via suppresses the other kind on ITS OWN layer pair only.**
/// `populateGenerateRules` skips a pair when a fixed tech via spans that pair, not whenever the
/// connect names one; the other levels of a multi-layer connect keep their generate rules.
pub(crate) fn fixed_via_spans_level(
    db: &Db,
    fixed: &FixedVias,
    connect: (&str, &str),
    level: (&str, &str),
) -> bool {
    fixed
        .iter()
        .find(|(l, u, ..)| l == connect.0 && u == connect.1)
        .is_some_and(|(_, _, named, ..)| named.iter().any(|n| tech_via_spans(db, n, level)))
}

/// The tech via this level takes: a `-fixed_vias` name of this connect spanning the level, else
/// any technology via spanning it (`populateTechVias`, per layer pair).
///
/// ⚠️ **The via must span the level, not the connect.** `M3 M6` names three vias, and each is
/// valid at one level of the stack only; matching on the connect would build VIA34 at every level.
///
/// 🔑 (OpenROAD #12366) **The fallback is per level too.** A level that none of the named vias
/// spans gets every tech via spanning it, exactly as a connect naming no via does; only a level a
/// named via spans is restricted to the named ones.
#[allow(clippy::type_complexity)]
pub(crate) fn fixed_tech_via(
    db: &Db,
    fixed: &FixedVias,
    connect: (&str, &str),
    level: (&str, &str),
) -> Option<(String, vyges_pdn::techvia::TechVia, Option<(i32, i32)>)> {
    let (_, _, named, pitch, dont_use) = fixed
        .iter()
        .find(|(l, u, ..)| l == connect.0 && u == connect.1)?;
    // 🔑 **A connect naming no via still gets the technology's.** `populateTechVias` falls back to
    // every tech via spanning the pair, and a technology with no VIARULE GENERATE — ASAP7's
    // `via_dontuse` LEF is exactly that — has nothing else to offer. ⚠️ Gated on the caller
    // finding no generate rule for the level, so this never preempts a rule-built via.
    let all;
    let names: &[String] = if named.iter().any(|n| tech_via_spans(db, n, level)) {
        named
    } else {
        all = db.tech_get_vias();
        &all
    };
    for name in names {
        // ⚠️ `Connect::filterVias` erases from the TECH VIA list as well as the generate rules,
        // and it searches rather than anchors — a partial match rejects the via.
        if dont_use.as_ref().is_some_and(|d| d.is_match(name)) {
            continue;
        }
        if !tech_via_spans(db, name, level) {
            continue;
        }
        let boxes: Vec<(String, Rect)> = db
            .tech_via_boxes(name)
            .unwrap_or_default()
            .into_iter()
            .map(|(l, x0, y0, x1, y1)| (db.layer_name_by_number(l), (x0, y0, x1, y1)))
            .collect();
        let is_cut = |l: &str| db.layer_get_type(l).unwrap_or_default() == "CUT";
        if let Some(g) = vyges_pdn::techvia::geometry(&boxes, level.0, &is_cut) {
            return Some((name.clone(), g, *pitch));
        }
    }
    None
}

/// **`CoreGrid::cleanupShapes`** — the outline of every fixed instance, on each layer it occupies.
///
/// 🔑 **A core-grid shape lying wholly inside a macro is removed**, before any via is made.
///
/// ⚠️ **The INSTANCE'S OUTLINE, not the geometry that put it on the layer.** The reference keys a
/// layer off the master having an obstruction or a pin there, and then indexes the whole bounding
/// box. A macro with a hole in its metal — obstruction bands at top and bottom and nothing between
/// — still swallows a strap that threads the gap, because what is tested is the outline.
///
/// ⚠️ **Wholly, so an overhang saves a shape.** A strap one unit past the macro's edge survives
/// where its neighbour a pitch inside does not, which is exactly the difference the reference shows.
///
/// ⚠️ **Every FIXED instance**, with no filter on class: unlike `getInstanceObstructions` this does
/// not skip core masters or end caps.
#[allow(clippy::type_complexity)]
pub(crate) fn macro_outlines(db: &Db) -> Vec<(String, Rect, std::rc::Rc<Vec<Rect>>)> {
    let mut out: Vec<(String, Rect, std::rc::Rc<Vec<Rect>>)> = Vec::new();
    for inst in db.block_get_insts() {
        if !db.inst_is_fixed(&inst) {
            continue;
        }
        // `getInstanceOutline` — the real outline (OVERLAP obstructions), its box the cheap first
        // test (upstream `a718d1cd60`: a shape in the notch of an L macro is core area).
        let shape = std::rc::Rc::new(super::instance_outline(db, &inst));
        let Some(outline) = shape.iter().copied().reduce(|a, c| (a.0.min(c.0), a.1.min(c.1), a.2.max(c.2), a.3.max(c.3))) else {
            continue;
        };
        let master = db.inst_get_master(&inst);
        let mut layers: Vec<String> = Vec::new();
        let note = |layers: &mut Vec<String>, n: String| {
            if !layers.contains(&n) {
                layers.push(n);
            }
        };
        for (layer, ..) in db.master_obstruction_boxes(&master).unwrap_or_default() {
            note(&mut layers, db.layer_name_by_number(layer));
        }
        for term in db.master_get_m_terms(&master) {
            for (layer, ..) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
                note(&mut layers, db.layer_name_by_number(layer));
            }
        }
        for l in layers {
            out.push((l, outline, std::rc::Rc::clone(&shape)));
        }
    }
    out
}

/// Whether an instance is connected to any of the grid's supply nets — `InstanceGrid::isValid`.
///
/// 🔑 **An instance grid that connects to no power or ground net is not built at all.**
///
/// An invalid grid becomes a `DummyInstanceGrid`, and `getGrids(true)` — which is what
/// `buildGrids` walks — excludes `kDummy`. So it contributes no ring, no strap, and no
/// obstruction.
///
/// ⚠️ This matters most where a pattern matches far more than intended: `-instances bump_*` on a
/// flip-chip design matches every bump, signal bumps included, and only the supply ones survive.
/// Building the rest gives them rings and straps that do not exist, and blankets the design in
/// grid obstructions that cut everything they touch.
pub(crate) fn instance_has_supply(db: &Db, inst: &str, nets: &[String]) -> bool {
    let master = db.inst_get_master(inst);
    db.master_get_m_terms(&master).into_iter().any(|term| {
        let net = db.iterm_get_net(inst, &term);
        !net.is_empty() && nets.contains(&net)
    })
}

/// ⛔ **MEASURED WRONG — not wired up. See the note at the end of this comment.**
///
/// The spacing the reference uses whenever it bloats a shape into an obstruction —
/// `TechLayer::getSpacing(width, length)`.
///
/// 🔑 **The table if the layer states one, the plain `SPACING` otherwise.** It is
/// `layer_->getSpacing(width, length)` under the hood, an ODB accessor that already falls back;
/// asking only for the V5.5 table returns nothing on a layer like Nangate45 metal1, which declares
/// `SPACING 0.065` and no `SPACINGTABLE`, and the shape is then not grown at all.
///
/// ⚠️ **Use this everywhere an obstruction is bloated OR a cut halo is taken.** Mixing the two
/// accessors is worse than picking either consistently: the cut extent is the bloated rect grown
/// by the cutting shape's halo, so a difference in one is indistinguishable from a difference in
/// the other, and they cancel on some designs and compound on others.
/// 🔑 **`TechLayer::getSpacing` is a MAXIMUM over two accessors, and the first of them is itself
/// four rules deep:**
///
/// where `dbTechLayer::getSpacing(width, length)` is itself the V5.4 RANGE rules, then the V5.5
/// table which overwrites them, then an over-range V5.4 rule, and only then the plain `SPACING`.
///
/// ✅ **WIRED 2026-09-05, after the `applyHalo` prerequisite landed.** Its history is worth
/// keeping, because the sequencing is the lesson:
///
/// - An early version read the chain as "the V5.5 table, else the plain `SPACING`" and cost seven
///   designs their exact match.
/// - This version — the chain as the source states it — was then measured twice and **left
///   unwired**, because across the suite it gained one design and cost three.
/// - 🔑 **All three losses were macro grids with HALOS, and the one it fixed had none.** That was
///   the note's own hypothesis, and it was right: `getInstanceObstructions(inst, halos_)` merges
///   the halo rect with the spacing rect and takes the LARGER per side, and our equivalent ADDED
///   one to the other — so widening the spacing term widened that error with it.
/// - `instance_obstructions` now takes `s.max(halo[i])` per side, as the reference does. With that
///   in place this wires cleanly: **112 / 2 of 114 comparable at pin `7d490b8`, from 111 / 3**,
///   `pads_ihp_sg13g2_balance` exact, and `macros_with_halo` and `macros_with_rings` — the very
///   cases predicted to break — still matching.
///
/// ⟹ **A correct rule can be net-negative until its prerequisite lands, and the way to tell that
/// from a wrong rule is that the losses share a feature the win does not have.**
///
/// ◐ **Two things this does NOT yet model**, both from `Shape::generateObstruction` and neither
/// exercised by any case in the corpus: the LEF58 `SPACINGTABLE PARALLELRUNLENGTH` rules
/// (`getTechLayerSpacingTablePrlRules`) and the end-of-line rules
/// (`getTechLayerSpacingEolRules`). `generateObstruction` merges all three and takes the most
/// restrictive box.
///
/// ⚠️ **Three repair-channel sites still ask `layer_find_v55_spacing`** (`build_repair` and its
/// two retries). Those compute a STRAP SPACING — a grid parameter — not an obstruction halo, and
/// they already fall back to the plain `SPACING`. Different quantity, deliberately left alone.
pub(crate) fn obstruction_spacing(db: &Db, layer: &str, width: i32, length: i32) -> i32 {
    let db_spacing = db.layer_get_spacing_for(layer, width, length).unwrap_or(0);
    let two_widths = db.layer_find_tw_spacing(layer, width, width, length).unwrap_or(0);
    db_spacing.max(two_widths)
}

/// What a layer permits a grid component to state, for [`vyges_pdn::validate`].
///
/// ℹ️ Read once per layer per run. Every field is a plain technology fact; the rules that read them
/// live in the library, where they can be tested without a LEF file.
pub(crate) fn layer_rules(db: &Db, layer: &str) -> Option<validate::LayerRules> {
    // ⚠️ **An unknown layer must answer `None`, never a rule set of zeroes.** Every generated
    // accessor reports a missing layer as `0`, and a maximum width of zero refuses every shape —
    // so a mistyped layer name would come back as a width violation on a layer that does not
    // exist. Naming a layer the technology does not have is its own diagnostic, raised elsewhere.
    if db.layer_get_type(layer).unwrap_or_default().is_empty() {
        return None;
    }
    Some(validate::LayerRules {
        name: layer.to_string(),
        min_width: db.layer_get_min_width(layer) as i32,
        // ⚠️ **An undeclared MAXWIDTH reads back as a very large number, not as zero** — odb's own
        // default. Clamping it here would refuse every wide strap in a technology that states no
        // maximum at all.
        max_width: db.layer_get_max_width(layer).min(i32::MAX as u32) as i32,
        direction: direction_of(db, layer),
        width_tables: db.layer_width_tables(layer).unwrap_or_default(),
        // ⚠️ The TECHNOLOGY's units, which is what the reference renders a diagnostic with
        // (`TechLayer::getLefUnits`), not the block's DEF units. They usually agree and the
        // message is wrong by a factor of the ratio when they do not.
        units_per_micron: db.tech_get_db_units_per_micron(),
        manufacturing_grid: db.manufacturing_grid().unwrap_or_default(),
    })
}

/// The minimum spacing beside a shape of `width`, as `TechLayer::getSpacing(width)` answers it.
///
/// Same rule as [`obstruction_spacing`] with a zero run length, named separately because this one
/// is a limit a stated spacing is CHECKED against rather than a keep-out geometry is built from.
pub(crate) fn min_spacing_for(db: &Db, layer: &str, width: i32) -> i32 {
    obstruction_spacing(db, layer, width, 0)
}

/// What a `kOverPads` connection needs in order to be REFINED after every component is built.
///
/// 🔑 **`PadDirectConnectionStraps::refineShapes` exists because an over-pad strap picks its slot
/// from the PAD's arithmetic and only afterwards discovers what stands between it and its target.**
/// If the via it would need is obstructed on an intermediate layer, the strap is removed and slid
/// along the pin, in manufacturing-grid steps, to the first place whose via is clear.
///
/// ⚠️ **A strap that finds nowhere legal is simply gone** — the removal happens first and there is
/// no path that puts it back.
///
/// ⚠️ **Only a shape that survived its cut UNCHANGED can be refined.** `replaceShape` carries a
/// shape's VIAS onto its pieces and nothing else, so a cut strap is absent from `target_shapes_`
/// and `strapViaIsObstructed` returns false for it without ever looking.
#[derive(Clone)]
pub(crate) struct OverPadStrap {
    pub net: String,
    pub layer: String,
    /// The strap as built, before any cut — the key that says whether it survived one.
    pub strap: Rect,
    pub target_layer: String,
    pub target: Rect,
    /// `org_pin_shape`: the terminal's merged pin rectangle in placed coordinates, which is the
    /// range the refined strap may slide within.
    pub pin: Rect,
    pub width: i32,
    pub horizontal: bool,
    /// The pad's own outline, for the over-pads half of `cutShapes` during a refine.
    pub inst: Rect,
}

/// One pad direct connection — a `PadDirectConnectionStraps` component.
///
/// 🔑 **One per (instance, terminal), and only where the terminal has pins FACING THE CORE.**
/// `setupDirectConnect` builds each component from `getPinsFacingCore`, so a pad whose supply pin
/// points outward gets none at all. That test needs the pin geometry, which is why this runs up
/// front rather than as a side effect of building straps — the reference does the same, at
/// `define_pdn_grid` time, because the obstruction set depends on the answer.
pub(crate) struct PadConnection {
    pub inst: String,
    /// The terminal this component belongs to. ⚠️ Part of its identity, not decoration: the
    /// reference names each component `<instance>/<terminal>`, and a pad with both a VDD and a VSS
    /// pin is two components.
    pub term: String,
    pub net: String,
    pub edge: vyges_pdn::pads::Edge,
    pub inst_rect: Rect,
    /// Every ROUTING pin of the terminal on a named layer. ⚠️ The strap's hold is taken from all
    /// of these, not only the ones facing the core.
    pub pins: Vec<vyges_pdn::pads::Pin>,
    /// The subset facing the core — the starting points, and the reason the component exists.
    pub facing: Vec<vyges_pdn::pads::Pin>,
    /// 🔑 **The key `getAssociatedStraps` sorts a pad's connections by**, and it is in MASTER
    /// coordinates, not placed ones: `getPinsByLayer` collects `mpin->getGeometry()` boxes and the
    /// sort compares those directly, while `makeShapesOverPads` applies the instance transform
    /// only afterwards — `transform.apply(pin_shape)`.
    ///
    /// ⚠️ Sorted on placed rects instead, a pad whose orientation reverses an axis orders its two
    /// connections the other way round: every slot coordinate correct, every one on the wrong net.
    pub sort_key: Rect,
    /// 🔑 **Set only for an OVER-PADS connection**, the fallback when nothing faces the core:
    /// `initialize` tries `getPinsFacingCore` and reaches for `getPinsFormingRing` only when that
    /// comes back empty. Carries the layer the strap runs on, over the pad rather than inward.
    pub over_pads: Option<String>,
}

/// The two refusals of `getPinsFormingRing`, against the master's own geometry.
///
/// ⚠️ Everything of the master counts — its obstructions AND every terminal's pins — since a
/// neighbouring pin above the strap's layer obstructs it just as an OBS box does.
fn may_run_over(
    db: &Db,
    master: &str,
    ring: &[vyges_pdn::pads::Pin],
    at: usize,
    routing: &[String],
) -> bool {
    let index_of = |layer: i64| -> Option<usize> {
        let name = db.layer_name_by_number(layer);
        routing.iter().position(|l| *l == name)
    };
    let obstructions: Vec<(usize, Rect)> = db
        .master_obstruction_boxes(master)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(l, x0, y0, x1, y1)| index_of(l).map(|i| (i, (x0, y0, x1, y1))))
        .collect();
    let geometry: Vec<(usize, Rect)> = db
        .master_get_m_terms(master)
        .iter()
        .flat_map(|t| db.mterm_pin_boxes(master, t).unwrap_or_default())
        .filter_map(|(l, x0, y0, x1, y1)| index_of(l).map(|i| (i, (x0, y0, x1, y1))))
        .collect();
    vyges_pdn::pads::may_run_over_pad(at, ring, &obstructions, &geometry)
}
/// The inner edge of the pad ring, which is what `-pad_offsets` is measured from.
///
/// 🔑 **`Rings::setPadOffset` walks the placed pads and pulls the die area inward**, one side at a
/// time, to the nearest pad edge facing the core:
///
/// - only masters whose type `isPad()` count, and ⚠️ **`PAD_AREAIO` is excluded** — an area-IO pad
///   sits over the core rather than around it and would collapse the boundary onto nothing;
/// - a pad belongs to a side only if it clears the core on that axis AND lies within the core's
///   extent on the other, so a corner pad — outside the core on both axes — is claimed by neither
///   and never sets a bound;
/// - the result starts as the DIE and only ever shrinks, so a side with no pad keeps the die edge.
///
/// ⚠️ **A design with no pads at all answers the core**, and the reference treats that as a
/// failure rather than a zero offset: `PDN-0105`, and the die is used instead.
pub(crate) fn pad_ring_inner(db: &Db, core: Rect, die: Rect) -> Rect {
    let inner = pad_ring_inner_area(db, core, die).unwrap_or(die);
    if inner == core {
        eprintln!(
            "vyges-pdn: unable to determine the location of the pad offset, \
             using the die boundary instead"
        );
        return die;
    }
    inner
}

/// `VoltageDomain::populatePadRingInnerArea` (upstream 4155ac31): the die pulled in to the inner
/// edge of the placed pads on each side that has them — or `None` when no pad set any side.
///
/// ⚠️ **`None` is not the die.** A design with no placed pads answers nothing, and
/// `-extend_to_pad_ring` refuses it (PDN-0242) where `-pad_offsets` falls back to the die.
pub(crate) fn pad_ring_inner_area(db: &Db, core: Rect, die: Rect) -> Option<Rect> {
    let mut pads = Vec::new();
    for inst in db.block_get_insts() {
        if !db.inst_is_placed(&inst) {
            continue;
        }
        let master = db.inst_get_master(&inst);
        if !db.master_is_pad(&master) {
            continue;
        }
        // ⚠️ **The string is not the enum name.** `dbMasterType::PAD_AREAIO` prints as
        // `"PAD AREAIO"` — `dbTypes.cpp` parses `"PAD AREAIO"` and returns the same with a space —
        // so a comparison against the underscored spelling silently matches nothing. This design's
        // 32 area-IO pads sit further in than the pad ring, so failing to exclude them pulls the
        // boundary onto them and every `-pad_offsets` ring lands tens of microns off.
        if db.master_get_type(&master).unwrap_or_default() == "PAD AREAIO" {
            continue;
        }
        let b = db.inst_bbox(&inst).unwrap_or_default();
        if b.len() == 4 {
            pads.push((b[0], b[1], b[2], b[3]));
        }
    }
    vyges_pdn::pads::ring_inner_area(&pads, core, die)
}


/// Every pad direct connection the grids will hold — `setupDirectConnect`, without building
/// anything.
///
/// ⚠️ **PLACED instances whose MASTER is a pad**, and nothing else: an unplaced pad has no
/// coordinates to reach from.
pub(crate) fn pad_connections(
    db: &Db,
    nets: &[String],
    layers: &[String],
    core: Rect,
) -> Vec<PadConnection> {
    let mut out = Vec::new();
    for inst in db.block_get_insts() {
        if !db.inst_is_placed(&inst) {
            continue;
        }
        let master = db.inst_get_master(&inst);
        if !db.master_is_pad(&master) {
            continue;
        }
        let b = db.inst_bbox(&inst).unwrap_or_default();
        if b.len() != 4 {
            continue;
        }
        let inst_rect = (b[0], b[1], b[2], b[3]);
        let Some(edge) = vyges_pdn::pads::pad_edge(inst_rect, core) else {
            continue; // no edge, or two of them: the reference refuses the pad
        };
        let orient = db.inst_get_orient(&inst);
        let master_size = (
            db.master_get_width(&master) as i32,
            db.master_get_height(&master) as i32,
        );
        for term in db.master_get_m_terms(&master) {
            let net = db.iterm_get_net(&inst, &term);
            if net.is_empty() || !nets.contains(&net) {
                continue;
            }
            // ⚠️ **ROUTING layers only**, and filtered to the layers the flag named where it did.
            // ⚠️ The master-coordinate boxes, kept for the sort key alone.
            let raw: Vec<Rect> = db
                .mterm_pin_boxes(&master, &term)
                .unwrap_or_default()
                .into_iter()
                .filter(|(l, ..)| {
                    let name = db.layer_name_by_number(*l);
                    db.layer_get_type(&name).unwrap_or_default() == "ROUTING"
                        && (layers.is_empty() || layers.contains(&name))
                })
                .map(|(_, x0, y0, x1, y1)| (x0, y0, x1, y1))
                .collect();
            let pins: Vec<vyges_pdn::pads::Pin> = db
                .mterm_pin_boxes(&master, &term)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(l, x0, y0, x1, y1)| {
                    let name = db.layer_name_by_number(l);
                    if db.layer_get_type(&name).unwrap_or_default() != "ROUTING" {
                        return None;
                    }
                    if !layers.is_empty() && !layers.contains(&name) {
                        return None;
                    }
                    let direction = direction_of(db, &name);
                    Some(vyges_pdn::pads::Pin {
                        // 🔑 **`place_in_bbox`, not `transform_rect` with an origin.** Rotating a
                        // master about the origin sends its geometry negative, and the instance
                        // origin that would put it back is not the bbox corner for every
                        // orientation. Shifting the transformed OUTLINE onto the instance's bbox
                        // is orientation-independent and cannot land a pin outside its own pad.
                        //
                        // ⚠️ It looked right on the east pads by luck — their numbers were
                        // plausible without being inside the instance. On the west pads it put
                        // every pin at a NEGATIVE x, off the die, so none of them faced the core
                        // and that whole edge connected to nothing.
                        rect: vyges_pdn::orient::place_in_bbox(
                            (x0, y0, x1, y1),
                            &orient,
                            master_size,
                            (inst_rect.0, inst_rect.1),
                        ),
                        layer: name,
                        direction,
                    })
                })
                .collect();
            let facing = vyges_pdn::pads::pins_facing_core(&pins, inst_rect, edge);
            // ⚠️ **A FALLBACK, tried only when nothing faces the core.** Reaching for it first
            // would rebuild every ordinary pad connection as an over-pad one.
            let (facing, over_pads) = if facing.is_empty() {
                let routing: Vec<String> = db
                    .layers_with_direction()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(n, _)| n)
                    .filter(|n| db.layer_get_type(n).unwrap_or_default() == "ROUTING")
                    .collect();
                let master_size = (
                    db.master_get_width(&master) as i32,
                    db.master_get_height(&master) as i32,
                );
                // ⛔ **`getPinsFormingRing` works entirely in MASTER coordinates**, and its last
                // refusal compares this terminal's ring pins against EVERY mterm's geometry:
                //
                // ```text
                // if (geo_layer->getNumber() == routing_layer->getNumber()) {
                //   for (auto* pin : pins) { if (pin->getBox().intersects(geo->getBox())) return {}; }
                // }
                // ```
                //
                // Both sides there are `getBox()` — master space. The instance transform is
                // applied later and only to the merged shape (`getMergedPinShape`).
                //
                // ⚠️ **We were comparing PLACED ring pins against MASTER geometry**, two different
                // spaces, so on any pad placed away from the origin the rectangles could not
                // intersect and the refusal never fired. Measured 2026-09-04 on
                // `pads_ihp_sg13g2_balance`: the reference reports *"vdd_pad_n/vdd has 0 pins"*
                // and rejects that connection for lack of connectivity, while `vdd_pad_n/vss` on
                // the same pad keeps its one pin. We built BOTH, which made the pad a group of two
                // rather than one — and `computeOverPadLanes` divides by `2 * (n + 1)`, so its
                // strap came out 13330 wide where the reference's is 20000.
                //
                // 🔑 So select the ring and test it in master space, and transform only what
                // survives.
                let pins_master: Vec<vyges_pdn::pads::Pin> = pins
                    .iter()
                    .zip(raw.iter())
                    .map(|(p, r)| vyges_pdn::pads::Pin { rect: *r, ..p.clone() })
                    .collect();
                match vyges_pdn::pads::pins_forming_ring(&pins_master, master_size, &routing) {
                    Some((ring, at)) if may_run_over(db, &master, &ring, at, &routing) => {
                        let placed: Vec<vyges_pdn::pads::Pin> = ring
                            .into_iter()
                            .map(|p| vyges_pdn::pads::Pin {
                                rect: vyges_pdn::orient::place_in_bbox(
                                    p.rect,
                                    &orient,
                                    master_size,
                                    (inst_rect.0, inst_rect.1),
                                ),
                                ..p
                            })
                            .collect();
                        (placed, Some(routing[at].clone()))
                    }
                    _ => continue, // no component at all, which is what the reference makes
                }
            } else {
                (facing, None)
            };
            out.push(PadConnection {
                inst: inst.clone(),
                term: term.clone(),
                net,
                edge,
                inst_rect,
                pins,
                facing,
                over_pads,
                sort_key: raw
                    .iter()
                    .copied()
                    .min()
                    .unwrap_or((i32::MAX, i32::MAX, i32::MAX, i32::MAX)),
            });
        }
    }
    // ⛔ **`setupDirectConnect` walks NET-MAJOR, not instance-major.**
    //
    // ```text
    // for (auto* net : getNets()) {
    //   for (auto* iterm : net->getITerms()) { ... iterms.push_back(iterm); }
    //   for (auto* iterm : iterms) { ... addStrap(std::move(pad_connect)); }
    // }
    // ```
    //
    // `addStrap` appends in that order and `Grid::makeShapes` walks the components in it, so the
    // net order decides which pad's group is built first — and a pad's group is cut against
    // everything already standing. ⚠️ We collected instance-major, which gives the same SET of
    // connections in a different order, and order is behaviour here for the same reason the
    // in-group balance is.
    //
    // 🔑 `nets` arrives in the domain's own order (power first, then ground), which is what
    // `getNets()` yields. A stable sort by net keeps the within-net order this loop produced.
    //
    // 🔑 **Within a net, `net->getITerms()` order** — the net's own terminal list, which is how
    // `setupDirectConnect` walks it, not the block's instance order. Each pad's component is
    // written as one (`GridComponent::writeToDb`) in that order, so the database lists a net's pad
    // straps by it; a set comparison saw the same shapes either way (15 pad cases, 2026-10-15).
    let iterm_order: std::collections::HashMap<String, Vec<String>> =
        nets.iter().map(|n| (n.clone(), db.net_iterms(n))).collect();
    out.sort_by_key(|c| {
        (
            nets.iter().position(|n| *n == c.net).unwrap_or(usize::MAX),
            iterm_order
                .get(&c.net)
                .and_then(|v| v.iter().position(|t| *t == format!("{}/{}", c.inst, c.term)))
                .unwrap_or(usize::MAX),
        )
    });
    // 🔑 **One connection TYPE per grid** — `PadDirectConnectionStraps::unifyConnectionTypes`,
    // called by `setupDirectConnect` over every connection it kept. Each pad chose alone (pins
    // facing the core → EDGE, else pins forming a ring → OVER PADS); if the grid holds BOTH kinds
    // the reference forces EDGE on all of them, re-initialises the over-pad ones with
    // `getPinsFacingCore` — which they failed already, so they end with no pins — and removes every
    // connection that can no longer connect. Observed with the reference's own `PDN Pad` debug on
    // `pads_connect_from_non_pref_edge`: `IO_FILL_IO_EAST_10_285/DVSS has 10 pins`, then
    // `has 0 pins`; ours built those 30 east fill-cell straps on Metal5.
    if std::env::var_os("PDN_WRITE_TRACE").is_some() {
        for c in &out {
            let pos = iterm_order.get(&c.net).and_then(|v| v.iter().position(|t| *t == format!("{}/{}", c.inst, c.term)));
            eprintln!("[padorder] {} {}/{} at {:?}", c.net, c.inst, c.term, pos);
        }
    }
    let has_edge = out.iter().any(|c| c.over_pads.is_none());
    let has_over = out.iter().any(|c| c.over_pads.is_some());
    if has_edge && has_over {
        out.retain(|c| c.over_pads.is_none());
    }
    out
}

/// The pad instances a `-connect_to_pads` grid holds a direct connection for.
///
/// ℹ️ **Trace only since upstream a49dde4.** These used to contribute no obstruction at all
/// (`makeInitialObstructions` skipped `Grid::getInstances()`); the skip list is now
/// `getObstructionExemptInstances()`, empty for a core grid, so a connected pad obstructs like any
/// padframe cell (see `instance_obstructions`).
///
/// ⚠️ **Membership is having the component, not having built anything.** A pad whose connection
/// produces no shape is still in the set, so this must not depend on the geometry succeeding.
/// ⚠️ But it DOES depend on a terminal having pins that face the core: testing merely for a supply
/// pin on a routing layer makes the set about twice too large, and a ring is then left UNDER-cut
/// instead of over-cut.
pub(crate) fn pad_connect_insts(
    db: &Db,
    nets: &[String],
    layers: &[String],
    core: Rect,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in pad_connections(db, nets, layers, core) {
        if !out.contains(&c.inst) {
            out.push(c.inst);
        }
    }
    out
}

/// **`CoreGrid::setupDirectConnect`** — a strap from every pad terminal to what it can reach.
///
/// One component per (net, pad instance, terminal): the pad's edge decides the direction, its
/// inner-edge pins are the starting points, and the nearest ring or stripe of the same net on a
/// connectable layer is the target.
///
/// ⚠️ **PLACED instances whose MASTER is a pad**, and nothing else — an unplaced pad has no
/// coordinates to reach from.
///
/// 🔑 **What counts as a target depends on WHERE `-connect_to_pads` was declared.** `isTargetShape`
/// answers STRIPE-or-RING by default, but `PdnGen::makeRing` overrides it for every pad strap it
/// creates.
///
/// ⚠️ So a flag on `add_pdn_ring` means **rings only** — a pad reaches the ring and stops. Allowing
/// stripes as well sends the strap past the ring to whatever lies further in, and the two overlapping
/// straps then merge into one that runs far too deep.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pad_strap_for(
    db: &Db,
    conn: &PadConnection,
    reaches: &dyn Fn(&str) -> Vec<String>,
    standing: &[(String, String, Rect, &'static str)],
    ring_only: bool,
    _core: Rect,
    die: Rect,
    // ⚠️ Which of this PAD's over-pad connections this is, and how many there are — they share
    // the pad's width, so one cannot be placed without knowing the others.
    // `(lane index, connections on this pad, explicit lane offset)`. The third is `Some` while
    // `buildOverPad` walks the pad looking for a lane that survives its cut.
    over_pad_slot: (usize, usize, Option<i32>),
    // Filled for an over-pads connection: what a later refine pass needs. See [`OverPadStrap`].
    refine: &mut Option<OverPadStrap>,
) -> Vec<(String, String, Rect, Rect)> {
    let mut out: Vec<(String, String, Rect, Rect)> = Vec::new();
    {
        let PadConnection {
            inst,
            term,
            net,
            edge,
            inst_rect,
            pins,
            facing,
            over_pads,
            ..
        } = conn;
        let (net, edge) = (net.clone(), *edge);
        {
            // 🔑 **One component per terminal.** `addShape` merges within a component, so two
            // pins of THIS terminal that line up on an axis become one strap — and two different
            // pads never join. Collected per layer here and collapsed below.
            let mut component: Vec<(String, Rect)> = Vec::new();
            let mut over_pins: Vec<vyges_pdn::pads::Pin> = Vec::new();
            // `org_pin_shape` — the merged pin rectangle before the slot replaces its across axis.
            let mut pin_extent: Rect = (0, 0, 0, 0);
            if let Some(layer) = over_pads {
                let ring = facing
                    .iter()
                    .map(|p| p.rect)
                    .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
                let (index, on_pad, offset_override) = over_pad_slot;
                if let Some(ring) = ring {
                    let horizontal =
                        matches!(edge, vyges_pdn::pads::Edge::East | vyges_pdn::pads::Edge::West);
                    let min_w = db.layer_get_min_width(layer) as i32;
                    let max_w = {
                        let m = db.layer_get_max_width(layer) as i32;
                        if m > 0 { m } else { i32::MAX }
                    };
                    let lay_sp = db.layer_get_spacing(layer);
                    let mfg = db.manufacturing_grid().unwrap_or_default().unwrap_or(1);
                    // ⛔ **An explicit offset still has to pass `computeOverPadLanes`.** The width
                    // is the pad's shared one either way, and a pad whose group is too large to
                    // fit builds nothing at any offset — `buildOverPad` is never reached, because
                    // `buildGroup` returns before it.
                    let slot_here = match offset_override {
                        Some(off) => vyges_pdn::pads::over_pad_lanes(
                            on_pad, *inst_rect, horizontal, min_w, max_w, lay_sp, mfg,
                        )
                        .map(|(w, _)| vyges_pdn::pads::slot_at_offset(ring, horizontal, off, w)),
                        None => vyges_pdn::pads::over_pad_strap(
                            ring, *inst_rect, horizontal, index, on_pad, min_w, max_w, lay_sp, mfg,
                        ),
                    };
                    if let Some(slot) = slot_here {
                        // The reference prints this as `Connecting using shape:`; keyed the way it
                        // names the connection so the two can be joined per connection.
                        if std::env::var_os("PDN_TRACE").is_some() {
                            eprintln!(
                                "[padslot] {inst}/{term}|{index}|{on_pad}|{},{},{},{}|{},{},{},{}",
                                slot.0, slot.1, slot.2, slot.3,
                                conn.sort_key.0, conn.sort_key.1,
                                conn.sort_key.2, conn.sort_key.3
                            );
                        }
                        // 🔑 **The slot is where the strap STARTS.** `makeShapesOverPads` ends in
                        // the same `getClosestShape` and `snapRectToClosestShape` an edge
                        // connection uses, so the slot reaches a target exactly as a pin does.
                        pin_extent = ring;
                        over_pins = vec![vyges_pdn::pads::Pin {
                            layer: layer.clone(),
                            rect: slot,
                            direction: direction_of(db, layer),
                        }];
                    }
                }
            }
            let starting: &[vyges_pdn::pads::Pin] =
                if over_pins.is_empty() { facing } else { &over_pins };
            // 🔑 **An over-pad connection makes ONE shape; an edge connection makes one per
            // layer it can reach.** The two paths differ here and nowhere else.
            //
            // ⚠️ **The over-pad loop keeps the LAST layer that answers, not the nearest of them.**
            // `Shape::ShapeTreeMap` is an `odb::PtrMap` ordered by database id, so the last is the
            // topmost layer carrying a target — and that choice decides where the strap ends.
            //
            // ⚠️ And it searches EVERY layer in the map. `connectableLayers` gates the edge path
            // alone; over the pad, a target on a layer no connect names is still taken.
            let candidates_on = |target_layer: &str| -> Vec<Rect> {
                standing
                    .iter()
                    .filter(|(n, l, _, kind)| {
                        *n == net
                            && l == target_layer
                            && if ring_only {
                                *kind == "RING"
                            } else {
                                matches!(*kind, "STRIPE" | "RING")
                            }
                    })
                    .map(|(_, _, r, _)| *r)
                    .collect()
            };
            let mut standing_layers: Vec<String> = Vec::new();
            for (_, l, _, _) in standing {
                if !standing_layers.contains(l) {
                    standing_layers.push(l.clone());
                }
            }
            standing_layers.sort_by_key(|l| routing_level(db, l));
            // ⚠️ **The over-pad rules follow the SLOT, not the flag.** `over_pads` says the pins
            // form a ring and a strap may run over them; `over_pins` says one was actually placed.
            // Where the slot came out narrower than the layer's minimum the reference builds
            // nothing at all, and this engine falls back to the edge path — so keying the
            // one-shape rule on the flag applied it to straps built from the pins facing the core,
            // and `pads_connect_from_non_pref_edge` grew ten Metal5 stubs that belong to neither
            // form. ℹ️ Whether that fallback should exist at all is a separate question, recorded
            // in the audit: the reference returns early and leaves the component empty.
            let over_pad_form = !over_pins.is_empty();
            for pin in starting {
                // Over the pad: the last layer that answers, and nothing else. Facing the core:
                // every connectable layer, each its own strap.
                let searched: Vec<String> = if over_pad_form {
                    standing_layers.clone()
                } else {
                    reaches(&pin.layer)
                };
                let mut chosen: Vec<(String, Rect)> = Vec::new();
                for target_layer in searched {
                    let Some(target) = vyges_pdn::pads::closest_target(
                        pin.rect,
                        edge,
                        die,
                        &candidates_on(&target_layer),
                    ) else {
                        continue;
                    };
                    if over_pad_form {
                        chosen.clear();
                    }
                    chosen.push((target_layer, target));
                }
                for (target_layer, target) in chosen {
                    // The reference's `Pad` group at 3 prints exactly this decision:
                    //   Connect iterm <inst>/<term> (<pin layer>/<box>) -> <net> (rect) on <layer>
                    // Emitted in the same shape so the chosen targets join on the iterm.
                    if std::env::var_os("PDN_TRACE").is_some() {
                        eprintln!(
                            "[padtarget] {inst}/{term}|{}|{target_layer}|{},{},{},{}",
                            pin.layer, target.0, target.1, target.2, target.3
                        );
                    }
                    // ⚠️ Zero means the layer states no maximum, not a maximum of nothing.
                    let max_width = Some(db.layer_get_max_width(&pin.layer) as i32).filter(|w| *w > 0);
                    let strap = vyges_pdn::pads::strap_to_shape(pin.rect, target, edge, max_width);
                    if over_pad_form {
                        *refine = Some(OverPadStrap {
                            net: net.clone(),
                            layer: pin.layer.clone(),
                            strap,
                            target_layer: target_layer.clone(),
                            target,
                            // 🔑 **The ORIGINAL pin rectangle, not the slot.** `target_pin_shape_`
                            // records `org_pin_shape`, taken before the across axis is replaced by
                            // the slot — so a refine may slide anywhere over the pin, not merely
                            // within the width the slot happened to get.
                            pin: pin_extent,
                            width: if edge.is_horizontal() {
                                pin.rect.3 - pin.rect.1
                            } else {
                                pin.rect.2 - pin.rect.0
                            },
                            horizontal: edge.is_horizontal(),
                            inst: *inst_rect,
                        });
                    }
                    // ℹ️ The terminal hold is taken after the merge below, from whichever pins
                    // end up inside the surviving strap.
                    component.push((pin.layer.clone(), strap));
                }
            }
            // ⚠️ Per LAYER: `shapes_` is keyed by layer, so straps on different layers never see
            // one another however they overlap.
            let mut layers_seen: Vec<String> = Vec::new();
            for (l, _) in &component {
                if !layers_seen.contains(l) {
                    layers_seen.push(l.clone());
                }
            }
            for l in layers_seen {
                let on_layer: Vec<(String, Rect)> = component
                    .iter()
                    .filter(|(cl, _)| *cl == l)
                    .map(|(_, r)| (net.clone(), *r))
                    .collect();
                for (_, rect) in vyges_pdn::shapes::add_shapes(&on_layer) {
                    // The strap is held wherever its own pin lies inside it.
                    let hold = pins
                        .iter()
                        .map(|p| p.rect)
                        .filter(|p| overlaps(*p, rect))
                        .fold(None::<Rect>, |acc, p| {
                            let clipped = (
                                p.0.max(rect.0),
                                p.1.max(rect.1),
                                p.2.min(rect.2),
                                p.3.min(rect.3),
                            );
                            Some(match acc {
                                None => clipped,
                                Some(a) => vyges_pdn::shapes::merge(a, clipped),
                            })
                        })
                        .unwrap_or(rect);
                    out.push((net.clone(), l.clone(), rect, hold));
                }
            }
        }
        // The per-component tally the reference's `Make` group prints as `cut=X->Y`, keyed the
        // way it names components, so the two lists diff directly.
        if std::env::var_os("PDN_TRACE").is_some() {
            eprintln!("[pad] {inst}/{term}|{}", out.len());
            // The shapes themselves, to join against the `+ <net> (rect) on <layer>` lines the
            // reference's `Shape` group prints under each component.
            for (_, layer, r, _) in &out {
                eprintln!(
                    "[padshape] {inst}/{term}|{layer}|{},{},{},{}",
                    r.0, r.1, r.2, r.3
                );
            }
        }
    }
    out
}

pub(crate) fn stack_layers(db: &Db, lower: &str, upper: &str) -> Vec<String> {
    let all: Vec<(String, i32, i32, bool)> = db
        .layers_with_direction()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let routing = db.layer_get_type(&name).unwrap_or_default() == "ROUTING";
            (name, i as i32, if routing { 1 } else { 0 }, false)
        })
        .collect();
    let num = |n: &str| {
        all.iter()
            .find(|(x, ..)| x == n)
            .map(|(_, i, ..)| *i)
            .unwrap_or(0)
    };
    let mut out = vec![lower.to_string()];
    out.extend(vyges_pdn::vias::intermediate_routing(
        &all,
        num(lower),
        num(upper),
    ));
    out.push(upper.to_string());
    out
}

/// One `VIARULE GENERATE`, reduced to what building a via from it needs.
pub(crate) struct ViaRule {
    /// ⚠️ Passed through when the via is created: with it odb writes a parameterised
    /// `+ VIARULE ... + CUTSIZE ... + ROWCOL ...`, and without it a list of explicit rectangles.
    /// The two describe the same metal and do not compare equal.
    pub(crate) name: String,
    pub(crate) lower: String,
    pub(crate) upper: String,
    pub(crate) cut: (i32, i32),
    /// Centre-to-centre, from the cut size and the rule's declared spacing.
    pub(crate) pitch: (i32, i32),
    pub(crate) bottom_enclosure: (i32, i32),
    pub(crate) top_enclosure: (i32, i32),
    /// ⚠️ **`None` means the rule states no range and applies at any width** — see
    /// [`vyges_pdn::viagen::rule_valid_for_width`].
    pub(crate) bottom_width: Option<(i32, i32)>,
    pub(crate) top_width: Option<(i32, i32)>,
    /// The cut layer this rule builds on.
    pub(crate) cut_layer: String,
}

/// The instances a `-macro` grid claims — `define_pdn_grid`'s `-instances`, `-cells` and `-default`.
///
/// ⚠️ **Both are unanchored REGEX searches**, not names and not globs: `get_insts` and
/// `get_masters` call Tcl's `regexp`, which searches. `-default` is `-cells ".*"`.
///
/// Two selections with different rules:
///
/// - **by instance**: every instance whose name matches, ⚠️ **fixed ones only** — a placed but
///   unfixed instance is warned about and skipped — then sorted unique by name;
/// - **by cell**: every MASTER whose name matches and ⚠️ **which is a BLOCK** — a standard cell
///   matching the pattern is passed over, which is what makes `-default`'s `.*` mean "every macro"
///   rather than "everything" — then every instance of those masters, cells in name order.
///
/// 🔑 **The order is the grid order**, and grids are built in order with each seeing what the ones
/// before it made. Two macros swapped here are two different answers.
pub(crate) fn select_instances(
    db: &Db,
    by_cell: bool,
    patterns: &[String],
    orients: &[String],
) -> Vec<String> {
    // ⚠️ An empty list matches everything; otherwise the match is EXACT, against odb's spelling.
    let oriented = |i: &String| {
        orients.is_empty()
            || orients
                .iter()
                .any(|o| vyges_pdn::orient::canonical(o) == db.inst_get_orient(i))
    };
    let matches = |pat: &str, name: &str| {
        regex::Regex::new(pat).map(|r| r.is_match(name)).unwrap_or(false)
    };
    let insts = db.block_get_insts();
    if !by_cell {
        let mut out: Vec<String> = insts
            .into_iter()
            .filter(|i| {
                db.inst_is_fixed(i) && patterns.iter().any(|p| matches(p, i)) && oriented(i)
            })
            .collect();
        out.sort();
        out.dedup();
        return out;
    }
    // Masters first, in name order, then their instances.
    let mut masters: Vec<String> = insts
        .iter()
        .map(|i| db.inst_get_master(i))
        .filter(|m| db.master_is_block(m) && patterns.iter().any(|p| matches(p, m)))
        .collect();
    masters.sort();
    masters.dedup();
    let mut out = Vec::new();
    for m in &masters {
        for i in &insts {
            if &db.inst_get_master(i) == m && oriented(i) {
                out.push(i.clone());
            }
        }
    }
    out
}

/// **Stage 3, in part** — the obstructions a fixed non-core instance puts on the grid.
///
/// `Grid::makeInitialObstructions` walks every FIXED instance and keeps the ones that are not core
/// cells. ⚠️ **An end cap is skipped unless it is a pad CORNER** — a standard-cell endcap sits in
/// the rows and obstructs nothing, and treating the two alike blocks every row end in the design.
///
/// Each of the master's obstruction boxes is then bloated by the layer's **flat** spacing —
/// `layer->getSpacing()`, not the width-dependent lookup used elsewhere — and transformed to where
/// the instance sits.
///
/// 🔑 **What this is for is not only cutting.** A macro obstruction is what refuses `extendTo` in
/// `repairVias`: without it a follow pin whose via reaches a strap beyond the macro is extended
/// straight through the macro, and the row it belongs to says nothing about it because the rows are
/// already split around the macro — so a rail runs far past where it belongs, at whichever macro
/// edge a strap sits close enough to pull on.
///
/// ℹ️ The master's PIN geometry is a second source the reference also collects here. Not built:
/// no case in the suite has turned on it yet, and it needs `generateObstruction` per pin shape.
/// 🔑 **Each obstruction is tagged with the instance it came from**, because an instance with a
/// grid of its own must not obstruct THAT grid. `buildGrids` hands `makeInitialObstructions` the
/// set of gridded instances as `skip_insts` and then puts their obstructions back through
/// `getGridLevelObstructions` — as shapes belonging to that grid, which its own cuts and extensions
/// ignore while every other grid still sees them.
///
/// ⚠️ Applied to everyone, a macro obstructs ITSELF: its metal blanket covers its own supply pins,
/// every via onto them is refused, and the straps laid across it are trimmed back to whatever
/// crosses at the edges. Skipped for everyone instead, the macro stops cutting its neighbours'
/// straps, which is just as wrong the other way.
/// The obstructions an instance contributes — `getInstanceObstructions`, which is its OBS boxes
/// and its PINS both.
///
/// 🔑 **Only the pin-derived ones carry a net**, and that is what decides whether a same-net shape
/// crossing them is cut. `getInstancePins` builds them as `Shape(layer, net, rect)` and
/// `getInstanceObstructions` then flips them to `kBlockObs`, which is exactly the pair
/// `Shape::cut`'s exemption tests for: same net, and a type other than `kShape`. A macro's OBS
/// boxes belong to no net and always cut.
/// 🔑 **Pad metal, marked in the obstruction's NET field** — the reference's `kPadObs`.
///
/// A padframe cell's pins are `kPadObs` carrying their net (upstream a49dde4), and `Shape::cut`
/// lets a shape overlap pad metal of its OWN net however the two overlap — a connection is meant to
/// land there — where any other same-net obstruction must lie wholly inside the shape. The net
/// field is read only by `cut_shapes`, so the marker lives there rather than in a fifth field
/// threaded through every obstruction list.
pub(crate) const PAD_OBS: &str = "\u{1}pad-obs:";

/// The net a pad-metal obstruction belongs to, if this obstruction net is one.
/// The owner a SYSTEM-RESERVED obstruction is given in the obstruction list: odb's marker for the
/// part of the bounding box a polygon die does not cover — an absence of die, not metal. A shape is
/// cut at its edge with no spacing owed (`Shape::getRectWithLargestObstructionHalo` returns the
/// bare rect for `die_absence_`). Never a real net name, so no same-net exemption can apply.
pub(crate) const DIE_ABSENCE: &str = "\u{0}die-absence";

pub(crate) fn pad_obs_net(obs_net: &str) -> Option<&str> {
    obs_net.strip_prefix(PAD_OBS)
}

/// A PADFRAME cell: a pad master, or a pad-corner endcap (`makeInitialObstructions`).
pub(crate) fn is_padframe(db: &Db, master: &str) -> bool {
    db.master_is_pad(master)
        || (db.master_is_end_cap(master)
            && matches!(
                db.master_get_type(master).unwrap_or_default().as_str(),
                "ENDCAP TOPLEFT" | "ENDCAP TOPRIGHT" | "ENDCAP BOTTOMLEFT" | "ENDCAP BOTTOMRIGHT"
            ))
}

/// `InstanceGrid::getPadObstructions` for ONE instance, whatever its class: its OBS split by its own
/// pin metal, the pinned part attributed to the pin's net, and its pins — all pad metal (`kPadObs`).
/// The macro edge pass cuts a pin's way out against its own macro's metal this way (upstream
/// 4155ac31), so a pin does not block itself.
pub(crate) fn pad_style_obstructions(db: &Db, inst: &str) -> Vec<(String, String, Rect, Option<String>, Rect)> {
    obstructions_of(db, &[], Some(inst))
}

pub(crate) fn instance_obstructions(
    db: &Db,
    halos: &[(String, [i32; 4])],
) -> Vec<(String, String, Rect, Option<String>, Rect)> {
    obstructions_of(db, halos, None)
}

fn obstructions_of(
    db: &Db,
    halos: &[(String, [i32; 4])],
    only: Option<&str>,
    // `(instance, layer, bloated rect, net, RAW rect)`.
    //
    // ⚠️ **The raw rect is carried for INSPECTION, not yet used.** `Shape::cut` measures its extent
    // from an obstruction's raw rect grown by the larger of the two halos, so an obstruction whose
    // two rects are the same reads as having no halo of its own — and every instance obstruction
    // here is pushed into `blockages` with the bloated rect in both fields. Whether that is wrong
    // is the open question; printing the pair is how it gets answered.
) -> Vec<(String, String, Rect, Option<String>, Rect)> {
    let mut out = Vec::new();
    for inst in db.block_get_insts() {
        if only.is_some_and(|o| o != inst) {
            continue;
        }
        let master = db.inst_get_master(&inst);
        if only.is_none() && db.master_is_core(&master) {
            continue;
        }
        // 🔑 **A PADFRAME cell — a pad, or a pad-corner endcap — obstructs as soon as it is
        // PLACED; anything else only when FIXED** (upstream a49dde4, `makeInitialObstructions`).
        // A padring is routinely handed over PLACED and the core grid connects to it anyway.
        let padframe = only.is_some() || is_padframe(db, &master);
        let positioned = if padframe { db.inst_is_placed(&inst) } else { db.inst_is_fixed(&inst) };
        if !positioned {
            continue;
        }
        // 🔑 **A pad CORNER is kept; a standard-cell endcap is not.** The reference switches on
        // the four corner types and `continue`s on everything else — "Master is a pad corner"
        // against "Master is a std cell endcap".
        //
        // ⚠️ **The strings carry a SPACE, not an underscore.** `dbMasterType::getString()` returns
        // the LEF `CLASS` spelling — `"ENDCAP TOPLEFT"`, `"PAD AREAIO"`, `"CORE SPACER"` — and the
        // underscore belongs to the C++ enum identifier alone. Compared against the enum spelling
        // this matched nothing, so every endcap was skipped and a pad corner's obstructions were
        // never collected. Found by making the same mistake a second time, on `PAD AREAIO`.
        if db.master_is_end_cap(&master)
            && !matches!(
                db.master_get_type(&master).unwrap_or_default().as_str(),
                "ENDCAP TOPLEFT" | "ENDCAP TOPRIGHT" | "ENDCAP BOTTOMLEFT" | "ENDCAP BOTTOMRIGHT"
            )
        {
            continue;
        }
        let orient = db.inst_get_orient(&inst);
        let offset = (db.inst_get_origin_x(&inst), db.inst_get_origin_y(&inst));
        // 🔑 **The halo belongs to the GRID that claims the instance**, and reaches the obstruction
        // only through it: `makeInitialObstructions` calls `getInstanceObstructions(inst)` with a
        // zero halo, while `InstanceGrid::getGridLevelObstructions` calls it with `halos_`. An
        // instance nobody grids is therefore bloated by its spacing alone.
        //
        // ⚠️ **The larger of the two per side, not their sum**: `applyHalo` is merged with the
        // spacing rect, so a halo smaller than the spacing changes nothing.
        //
        // ⚠️ And it is what makes a macro obstruct a strap it does not touch — a 2 um halo reaches
        // 4000 units past the macro, and the strap 2080 away from it is cut after all.
        let halo = halos
            .iter()
            .find(|(i, _)| *i == inst)
            .map(|(_, h)| *h)
            .unwrap_or([0; 4]);
        // 🔑 **A padframe cell's pin metal, per layer and per net** (master coordinates) — what
        // `getPadObstructions` splits its OBS against. Only terminals with a net: metal that
        // belongs to nothing the grid can claim stays opaque.
        let pin_metal: Vec<(i64, String, Rect)> = if padframe {
            db.master_get_m_terms(&master)
                .into_iter()
                .filter_map(|term| {
                    let net = db.iterm_get_net(&inst, &term);
                    (!net.is_empty()).then_some((term, net))
                })
                .flat_map(|(term, net)| {
                    db.mterm_pin_boxes(&master, &term)
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |(l, a, b, c, d)| (l, net.clone(), (a, b, c, d)))
                })
                .collect()
        } else {
            Vec::new()
        };
        for (layer, x0, y0, x1, y1) in db.master_obstruction_boxes(&master).unwrap_or_default() {
            let name = db.layer_name_by_number(layer);
            // One piece of this OBS (master coordinates), with the net it belongs to if any.
            let mut push_piece = |piece: Rect, net: Option<String>| {
                let (px0, py0, px1, py1) = piece;
                // ◐ **The layer's plain spacing, NOT its table**, for an ordinary instance.
                // `generateObstruction` bloats by the spacing the technology states, which for a
                // layer declaring only a `SPACINGTABLE PARALLELRUNLENGTH` — Nangate45 metal9 — is
                // more than this gives.
                //
                // ⚠️ **Measured: indexing the table here instead costs four designs.** So the
                // reference is not simply applying the table to a master's OBS boxes, whatever
                // `generateObstruction` reads like. Left alone until what it does apply is known.
                //
                // 🔑 **A padframe cell's OBS piece is sized from ITS OWN metal** —
                // `getPadObstructions` calls `generateObstruction` on each piece, whose spacing is
                // the layer's `getSpacing(width, length)` (with the two-widths table). Measured
                // with `pdn-pad-obs-trace.py` on `pads_via_repair_through_pads`: 2,445 of 330,268
                // pad shapes take 600 there where the plain spacing gave 460/560.
                let s = if padframe {
                    let (w, len) = ((px1 - px0).min(py1 - py0), (px1 - px0).max(py1 - py0));
                    obstruction_spacing(db, &name, w, len)
                } else {
                    db.layer_get_spacing(&name)
                };
                let bloated = (
                    px0 - s.max(halo[0]),
                    py0 - s.max(halo[1]),
                    px1 + s.max(halo[2]),
                    py1 + s.max(halo[3]),
                );
                // 🔑 **Every piece of a padframe cell is PAD metal (`kPadObs`)**, the unpinned
                // ones too — they are marked with an EMPTY pad net, which belongs to no strap and
                // so blocks every net exactly as a netless obstruction does. The marker is what
                // lets an edge connection leave the pads' own metal out (upstream 4155ac31).
                let net = if padframe { Some(net.unwrap_or_else(|| PAD_OBS.to_string())) } else { net };
                out.push((
                    inst.clone(),
                    name.clone(),
                    vyges_pdn::orient::transform_rect(bloated, &orient, offset),
                    net,
                    vyges_pdn::orient::transform_rect(piece, &orient, offset),
                ));
            };
            let obs = (x0, y0, x1, y1);
            let pins: Vec<&(i64, String, Rect)> =
                pin_metal.iter().filter(|(l, ..)| *l == layer).collect();
            if pins.is_empty() {
                push_piece(obs, None);
                continue;
            }
            // 🔑 **A pad's OBS is split by its own pin metal** (upstream a49dde4
            // `getPadObstructions`): the part no pin covers blocks every net, and the part a pin
            // of net N covers is N's own metal — pad metal (`kPadObs`) N's straps may land on.
            // Witnessed on `pads_straps_through_pads` (ihp sg13g2 pads), where 1,484 reference
            // obstruction pieces were missing from ours unsplit.
            let inside = |c: Rect, r: Rect| r.0 <= c.0 && c.2 <= r.2 && r.1 <= c.1 && c.3 <= r.3;
            let mut edges = vec![obs];
            edges.extend(pins.iter().map(|(_, _, r)| *r));
            for piece in vyges_pdn::shapes::rectangles_where(&edges, |c| {
                inside(c, obs) && !pins.iter().any(|(_, _, p)| inside(c, *p))
            }) {
                push_piece(piece, None);
            }
            let mut nets: Vec<&String> = Vec::new();
            for (_, n, _) in &pins {
                if !nets.contains(&n) {
                    nets.push(n);
                }
            }
            for net in nets {
                for piece in vyges_pdn::shapes::rectangles_where(&edges, |c| {
                    inside(c, obs) && pins.iter().any(|(_, n, p)| n == net && inside(c, *p))
                }) {
                    push_piece(piece, Some(format!("{PAD_OBS}{net}")));
                }
            }
        }
        // 🔑 **An instance obstructs through its PINS as well as its OBS**, and the second half is
        // the larger one on a macro that declares no obstruction layer at all.
        //
        // ⚠️ **Every terminal, not only the supply ones.** `getInstancePins` walks all the
        // instance's iterms; a signal pin keeps a strap off just as a power pin does.
        //
        // ⚠️ **The halo goes on the axes matching the LAYER'S OWN direction**, not on both — a
        // horizontal layer takes it in x and a vertical one in y. The obstruction rect is bloated
        // by the pin's own spacing first, and the halo may only grow it (`rect_is_min`).
        for term in db.master_get_m_terms(&master) {
            for (layer, x0, y0, x1, y1) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
                let name = db.layer_name_by_number(layer);
                if db.layer_get_type(&name).unwrap_or_default() != "ROUTING" {
                    continue;
                }
                let raw = (x0, y0, x1, y1);
                let (w, len) = (
                    (raw.2 - raw.0).min(raw.3 - raw.1),
                    (raw.2 - raw.0).max(raw.3 - raw.1),
                );
                let s = obstruction_spacing(db, &name, w, len);
                let obs = (raw.0 - s, raw.1 - s, raw.2 + s, raw.3 + s);
                let dir = direction_of(db, &name);
                let haloed = (
                    if dir == Direction::Horizontal { obs.0 - halo[0] } else { obs.0 },
                    if dir == Direction::Vertical { obs.1 - halo[1] } else { obs.1 },
                    if dir == Direction::Horizontal { obs.2 + halo[2] } else { obs.2 },
                    if dir == Direction::Vertical { obs.3 + halo[3] } else { obs.3 },
                );
                out.push((
                    inst.clone(),
                    name,
                    vyges_pdn::orient::transform_rect(haloed, &orient, offset),
                    // ⚠️ An unconnected terminal answers with an empty name, which must not be
                    // read as a net — every such pin would then share one and exempt each other.
                    // A padframe cell's pin is PAD metal (`kPadObs`) — see [`PAD_OBS`].
                    // An unconnected padframe pin is still pad metal, of no net.
                    match Some(db.iterm_get_net(&inst, &term)).filter(|n| !n.is_empty()) {
                        Some(n) if padframe => Some(format!("{PAD_OBS}{n}")),
                        None if padframe => Some(PAD_OBS.to_string()),
                        other => other,
                    },
                    vyges_pdn::orient::transform_rect(raw, &orient, offset),
                ));
            }
        }
    }
    out
}

/// **The width a via NEEDS on a layer** — `Connect::getMinWidth`.
///
/// 🔑 **Not the layer's minimum width.** It is that plus **twice the worst enclosure** the cut
/// layers on either side ask for, so that a via actually fits rather than merely the metal.
///
/// The worst enclosure is the largest overhang any of that cut layer's enclosure rules states, and
/// the largest any generate rule touching it declares.
///
/// ℹ️ The reference also consults single-box tech vias — `(max_size - max_via_size - min_width) / 2`
/// — which is not built here; every technology in the suite that tapers states generate rules.
pub(crate) fn via_min_width(db: &Db, layer: &str, rules: &[ViaRule]) -> i32 {
    let min_width = db.layer_get_min_width(layer) as i32;
    let all: Vec<String> = db
        .layers_with_direction()
        .unwrap_or_default()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let idx = all.iter().position(|n| n == layer);
    let cut_next = |from: usize, up: bool| -> Option<String> {
        let mut i = from;
        loop {
            i = if up { i.checked_add(1)? } else { i.checked_sub(1)? };
            let n = all.get(i)?;
            if db.layer_get_type(n).unwrap_or_default() == "CUT" {
                return Some(n.clone());
            }
        }
    };
    let mut worst = 0;
    if let Some(i) = idx {
        for cut in [cut_next(i, false), cut_next(i, true)].into_iter().flatten() {
            for k in 0..db.num_layer_get_tech_layer_cut_enclosure_rules(&cut) {
                worst = worst
                    .max(db.cutenclosurerule_get_first_overhang(&cut, k))
                    .max(db.cutenclosurerule_get_second_overhang(&cut, k));
            }
            // ⚠️ A generate rule counts where it TOUCHES the cut layer, whichever of its three
            // entries names it — the enclosures taken are the rule's, not that entry's.
            for r in rules.iter().filter(|r| r.cut_layer == cut) {
                for (x, y) in [r.bottom_enclosure, r.top_enclosure] {
                    worst = worst.max(x).max(y);
                }
            }
        }
    }
    min_width + 2 * worst
}

/// Every generate rule the technology declares.
///
/// ⚠️ **The three layer entries of a rule are not in a guaranteed order**, so the cut layer is
/// found by which entry carries a RECTANGLE rather than by position: the lower and upper entries
/// carry enclosures, the cut entry carries the cut's shape. Indexing them 0/1/2 works on the
/// technologies where the order happens to hold and silently swaps enclosures on the others.
pub(crate) fn via_rules(db: &Db) -> Vec<ViaRule> {
    let mut out = Vec::new();
    for g in 0..db.tech_get_via_generate_rules().len() {
        let n = db.techviagenrule_get_via_layer_rule_count(g) as usize;
        let (mut cut, mut pitch) = ((0, 0), (0, 0));
        let mut cut_layer = String::new();
        let (mut layers, mut encs) = (Vec::new(), Vec::new());
        let mut widths: Vec<Option<(i32, i32)>> = Vec::new();
        for l in 0..n {
            let layer = db.techvialayerrule_get_layer(g, l);
            match db.via_layer_rule_rect(g, l) {
                Some(r) => {
                    cut_layer = layer.clone();
                    cut = (r.2 - r.0, r.3 - r.1);
                    let sp = (
                        db.techvialayerrule_get_spacing_x_spacing(g, l),
                        db.techvialayerrule_get_spacing_y_spacing(g, l),
                    );
                    // The rule states spacing; the generator works in pitch. A rule with no
                    // spacing gives a pitch of exactly one cut, which is a single-cut via.
                    pitch = (sp.0.max(cut.0), sp.1.max(cut.1));
                }
                None => {
                    // ⚠️ **Oriented for the layer.** The reference builds its enclosure from the
                    // rule's two overhangs and then swaps them so the smaller sits on the layer's
                    // constrained axis. Taking them as written leaves a horizontal layer carrying
                    // the vertical layer's enclosure and vice versa.
                    let raw = vyges_pdn::viagen::Enclosure {
                        x: db.techvialayerrule_get_enclosure_overhang1(g, l),
                        y: db.techvialayerrule_get_enclosure_overhang2(g, l),
                    };
                    let e = vyges_pdn::viagen::swap_for_layer(raw, direction_of(db, &layer));
                    layers.push(layer);
                    encs.push((e.x, e.y));
                    widths.push(db.techvialayerrule_has_width(g, l).then(|| {
                        (
                            db.techvialayerrule_get_width_min_width(g, l),
                            db.techvialayerrule_get_width_max_width(g, l),
                        )
                    }));
                }
            }
        }
        if layers.len() == 2 && cut.0 > 0 {
            // 🔑 **The rule's layers are sorted by LAYER NUMBER, never taken in the order the LEF
            // declares them.** `GenerateViaGenerator`'s constructor collects the three, sorts them
            // with `l->getNumber() < r->getNumber()` and indexes bottom/cut/top from that.
            //
            // ⚠️ **And a technology really does write one the other way round.** Nangate45 declares
            // `VIARULE Via9Array-0 GENERATE` as `metal10` then `metal9`, alone among its rules.
            // Read in order it becomes a metal10 -> metal9 rule, no rule is found for the
            // metal9/metal10 pair, and every via on that pair falls through to the technology's
            // own — which is a fallback the reference reaches only when no rule was buildable.
            let (lo, hi) = vyges_pdn::viagen::rule_layer_order(
                routing_level(db, &layers[0]),
                routing_level(db, &layers[1]),
            );
            out.push(ViaRule {
                name: db.techviagenrule_get_name(g),
                lower: layers[lo].clone(),
                upper: layers[hi].clone(),
                cut,
                pitch,
                bottom_enclosure: encs[lo],
                top_enclosure: encs[hi],
                bottom_width: widths[lo],
                top_width: widths[hi],
                cut_layer,
            });
        }
    }
    out
}

pub(crate) fn rows_of(db: &Db) -> Vec<followpins::Row> {
    let mut out = Vec::new();
    for i in 0.. {
        match db.nth_row(i) {
            Ok(Some((bbox, site, orient))) if bbox.len() == 4 => {
                // ⚠️ The SITE's height, not the row's — `determinePitch` picks the minimum by
                // site and only then measures that row's bbox. See `followpins::row_height`.
                let site_height = db.site_get_height(&site);
                // ⚠️ A hybrid site's row is skipped entirely by `makeShapes` — its row pattern
                // already holds the rails.
                let has_row_pattern = db.site_has_row_pattern(&site);
                out.push(followpins::Row {
                    bbox: (bbox[0], bbox[1], bbox[2], bbox[3]),
                    site,
                    orient,
                    site_height,
                    has_row_pattern,
                })
            }
            _ => break,
        }
    }
    out
}

pub(crate) fn area(db: &Db, core: bool) -> Rect {
    if core {
        (
            db.block_get_core_area_x_min(),
            db.block_get_core_area_y_min(),
            db.block_get_core_area_x_max(),
            db.block_get_core_area_y_max(),
        )
    } else {
        (
            db.block_get_die_area_x_min(),
            db.block_get_die_area_y_min(),
            db.block_get_die_area_x_max(),
            db.block_get_die_area_y_max(),
        )
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use vyges_pdn::viagen::Enclosure;

    /// A two-metal technology whose cut layer carries one plain LEF58 enclosure of 0.01 um and
    /// four CONDITIONAL ones of 0.05 um (upstream gtest
    /// `ViaGeneratorSkipsConditionalCutEnclosureRules`, as a LEF).
    const CONDITIONAL_LEF: &str = r#"VERSION 5.8 ;
BUSBITCHARS "[]" ;
DIVIDERCHAR "/" ;
UNITS
  DATABASE MICRONS 1000 ;
END UNITS
MANUFACTURINGGRID 0.005 ;
PROPERTYDEFINITIONS
  LAYER LEF58_ENCLOSURE STRING ;
END PROPERTYDEFINITIONS
LAYER M1
  TYPE ROUTING ;
  DIRECTION HORIZONTAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
END M1
LAYER V1
  TYPE CUT ;
  WIDTH 0.1 ;
  SPACING 0.1 ;
  PROPERTY LEF58_ENCLOSURE "
    ENCLOSURE 0.01 0.01 ;
    ENCLOSURE 0.05 0.05 EXTRACUT ;
    ENCLOSURE 0.05 0.05 REDUNDANTCUT 0.1 ;
    ENCLOSURE 0.05 0.05 PARALLEL 0.1 WITHIN 0.1 ;
    ENCLOSURE 0.05 0.05 CONCAVECORNERS 2 ;
  " ;
END V1
LAYER M2
  TYPE ROUTING ;
  DIRECTION VERTICAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
END M2
END LIBRARY
"#;

    /// 🔑 E11a (OpenROAD #12366): conditional LEF58 cut-enclosure rules (EXTRACUT, REDUNDANTCUT,
    /// PARALLEL, CONCAVECORNERS) need extra cuts or neighbouring wires and are ignored when a
    /// power-grid via is sized on its own: only the plain 0.01 rule is a candidate, on both sides.
    #[test]
    fn conditional_cut_enclosure_rules_are_not_candidates() {
        let dir = std::env::temp_dir().join(format!("vyges-pdn-e11a-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let lef = dir.join("conditional.lef");
        std::fs::write(&lef, CONDITIONAL_LEF).expect("write lef");
        let mut db = Db::new();
        db.read_lef(&lef).expect("the LEF reads");
        // The fixture is what it claims to be: all five rules parsed, four of them conditional.
        assert_eq!(db.num_layer_get_tech_layer_cut_enclosure_rules("V1"), 5);
        let conditional = (0..5)
            .filter(|&i| {
                vyges_pdn::viagen::is_conditional_cut_enclosure_rule(
                    db.cutenclosurerule_is_extra_cut_valid("V1", i),
                    db.cutenclosurerule_is_redundant_cut_valid("V1", i),
                    db.cutenclosurerule_is_parallel_valid("V1", i),
                    db.cutenclosurerule_is_concave_corners_valid("V1", i),
                )
            })
            .count();
        assert_eq!(conditional, 4);
        for above in [true, false] {
            let got = enclosure_candidates(
                &db,
                "V1",
                (100, 100),
                (0, 0, 2000, 2000),
                Direction::Horizontal,
                above,
                None,
                false,
                None,
            );
            assert_eq!(got, vec![Enclosure { x: 10, y: 10 }], "above={above}");
        }
    }

    /// A cut layer whose only enclosure rule is width-conditioned and BELOW: 0.05 on the lower
    /// metal once that metal is at least `WIDTH` wide.
    fn width_enclosure_lef(min_width: &str) -> String {
        CONDITIONAL_LEF.replace(
            r#"  PROPERTY LEF58_ENCLOSURE "
    ENCLOSURE 0.01 0.01 ;
    ENCLOSURE 0.05 0.05 EXTRACUT ;
    ENCLOSURE 0.05 0.05 REDUNDANTCUT 0.1 ;
    ENCLOSURE 0.05 0.05 PARALLEL 0.1 WITHIN 0.1 ;
    ENCLOSURE 0.05 0.05 CONCAVECORNERS 2 ;
  " ;
"#,
            &format!("  PROPERTY LEF58_ENCLOSURE \"\n    ENCLOSURE BELOW 0.05 0.05 WIDTH {min_width} ;\n  \" ;\n"),
        )
    }

    /// 🔑 E8e, ported from upstream TestConnect
    /// `ParallelOffsetEndStrapsRecheckMergedSharedLayer{Upper,Lower}ViaEnclosure` (#12566): a
    /// 110 x 50 cut built with 10 of enclosure, its end via moved so the merged pad is 110 wide.
    /// A 0.05 rule valid from width 120 does not reach it and the via stays; valid from 100 it
    /// does, and the via fails. Only the face the rule names is judged, and only when asked to.
    #[test]
    fn a_moved_via_is_rechecked_against_width_enclosure_rules_on_the_merged_metal() {
        let merged = (0, 1000, 5000, 1110);
        let rc = vyges_pdn::viagen::Recheck {
            layers: ("M1".into(), "M2".into()),
            cut_layer: "V1".into(),
            cut: (110, 50),
            built: (Enclosure { x: 10, y: 10 }, Enclosure { x: 10, y: 10 }),
            rule_enclosure: Some(((10, 10), (10, 10))),
            total_cuts: 1,
            ..Default::default()
        };
        for (min_width, holds) in [("0.12", true), ("0.10", false)] {
            let dir = std::env::temp_dir().join(format!("vyges-pdn-e8e-{}-{min_width}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            let lef = dir.join("width-enclosure.lef");
            std::fs::write(&lef, width_enclosure_lef(min_width)).expect("write lef");
            let mut db = Db::new();
            db.read_lef(&lef).expect("the LEF reads");
            let h = Direction::Horizontal;
            assert_eq!(recheck_constraints(&db, &rc, merged, true, true, h), holds, "WIDTH {min_width}");
            // the rule names the BELOW face; the top face is not judged by it
            assert!(recheck_constraints(&db, &rc, merged, false, true, h), "WIDTH {min_width} top");
            // without the enclosure half (no end via moved) only the minimum-cut half runs
            assert!(recheck_constraints(&db, &rc, merged, true, false, h), "WIDTH {min_width} no-enc");
        }
    }

    /// Three metals, a tech via per level, no generate rules.
    const TWO_LEVEL_LEF: &str = r#"VERSION 5.8 ;
BUSBITCHARS "[]" ;
DIVIDERCHAR "/" ;
UNITS
  DATABASE MICRONS 1000 ;
END UNITS
MANUFACTURINGGRID 0.005 ;
LAYER M1
  TYPE ROUTING ;
  DIRECTION HORIZONTAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
END M1
LAYER V1
  TYPE CUT ;
  WIDTH 0.1 ;
  SPACING 0.1 ;
END V1
LAYER M2
  TYPE ROUTING ;
  DIRECTION VERTICAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
END M2
LAYER V2
  TYPE CUT ;
  WIDTH 0.1 ;
  SPACING 0.1 ;
END V2
LAYER M3
  TYPE ROUTING ;
  DIRECTION HORIZONTAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
END M3
VIA VIA12 DEFAULT
  LAYER M1 ;
    RECT -0.06 -0.06 0.06 0.06 ;
  LAYER V1 ;
    RECT -0.05 -0.05 0.05 0.05 ;
  LAYER M2 ;
    RECT -0.06 -0.06 0.06 0.06 ;
END VIA12
VIA VIA23 DEFAULT
  LAYER M2 ;
    RECT -0.06 -0.06 0.06 0.06 ;
  LAYER V2 ;
    RECT -0.05 -0.05 0.05 0.05 ;
  LAYER M3 ;
    RECT -0.06 -0.06 0.06 0.06 ;
END VIA23
END LIBRARY
"#;

    /// 🔑 OpenROAD #12366 (gtest `FixedViaScopesSuppressionPerLayerPair`): a via fixed on one
    /// layer pair of a multi-layer connect governs that pair only. M1-M3 fixing VIA12 takes VIA12
    /// on M1-M2; M2-M3 is not restricted to the named list (nothing named spans it) and falls back
    /// to the technology's own vias for that pair, as a connect naming no via does.
    #[test]
    fn a_fixed_via_governs_only_the_level_it_spans() {
        let dir = std::env::temp_dir().join(format!("vyges-pdn-fixed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let lef = dir.join("two_level.lef");
        std::fs::write(&lef, TWO_LEVEL_LEF).expect("write lef");
        let mut db = Db::new();
        db.read_lef(&lef).expect("the LEF reads");
        assert_eq!(db.tech_get_vias(), vec!["VIA12".to_string(), "VIA23".to_string()]);
        let fixed = vec![(
            "M1".to_string(),
            "M3".to_string(),
            vec!["VIA12".to_string()],
            None,
            None::<regex::Regex>,
        )];
        let connect = ("M1", "M3");
        assert!(fixed_via_spans_level(&db, &fixed, connect, ("M1", "M2")));
        assert!(!fixed_via_spans_level(&db, &fixed, connect, ("M2", "M3")));
        let name = |level| fixed_tech_via(&db, &fixed, connect, level).map(|(n, ..)| n);
        assert_eq!(name(("M1", "M2")).as_deref(), Some("VIA12"));
        assert_eq!(name(("M2", "M3")).as_deref(), Some("VIA23"));
    }

    /// Five layers; V1 declares cut class VC, V0 declares none.
    const MIN_CUT_LEF: &str = r#"VERSION 5.8 ;
BUSBITCHARS "[]" ;
DIVIDERCHAR "/" ;
UNITS
  DATABASE MICRONS 1000 ;
END UNITS
MANUFACTURINGGRID 0.005 ;
PROPERTYDEFINITIONS
  LAYER LEF58_CUTCLASS STRING ;
  LAYER LEF58_MINIMUMCUT STRING ;
END PROPERTYDEFINITIONS
LAYER M0
  TYPE ROUTING ;
  DIRECTION HORIZONTAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
  PROPERTY LEF58_MINIMUMCUT "MINIMUMCUT 2 WIDTH 0.05 FROMABOVE ;" ;
END M0
LAYER V0
  TYPE CUT ;
  WIDTH 0.05 ;
  SPACING 0.1 ;
END V0
LAYER M1
  TYPE ROUTING ;
  DIRECTION VERTICAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
  MINIMUMCUT 3 WIDTH 0.05 FROMBELOW ;
  PROPERTY LEF58_MINIMUMCUT "MINIMUMCUT CUTCLASS VC 6 WIDTH 0.1 ;" ;
END M1
LAYER V1
  TYPE CUT ;
  WIDTH 0.05 ;
  SPACING 0.1 ;
  PROPERTY LEF58_CUTCLASS "CUTCLASS VC WIDTH 0.05 LENGTH 0.05 ;" ;
END V1
LAYER M2
  TYPE ROUTING ;
  DIRECTION HORIZONTAL ;
  PITCH 0.2 ;
  WIDTH 0.1 ;
  PROPERTY LEF58_MINIMUMCUT "MINIMUMCUT CUTCLASS VC 4 WIDTH 0.1 FROMBELOW ;" ;
END M2
END LIBRARY
"#;

    /// 🔑 `TechLayer::getMinCutRules` (upstream gtests `GetMinCutRules*`): 5.4 rules first, then
    /// LEF58; FROMBELOW makes an `above` rule and FROMABOVE a `below` one; a classed LEF58 rule
    /// binds the class on each adjacent cut layer that declares it, FROMBELOW looking only down.
    #[test]
    fn min_cut_rules_read_both_lef_versions_and_bind_classes_to_their_cut_layer() {
        use vyges_pdn::viagen::MinCutRule;
        let dir = std::env::temp_dir().join(format!("vyges-pdn-mincut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let lef = dir.join("min_cut.lef");
        std::fs::write(&lef, MIN_CUT_LEF).expect("write lef");
        let mut db = Db::new();
        db.read_lef(&lef).expect("the LEF reads");
        let r = |width, cuts, above, below, class: Option<&str>| MinCutRule {
            width,
            cuts,
            above,
            below,
            cut_class: class.map(str::to_string),
        };
        assert_eq!(min_cut_rules(&db, "M0"), vec![r(50, 2, false, true, None)]);
        // V0 below M1 has no class VC, V1 above it does: one classed rule, after the 5.4 one.
        assert_eq!(
            min_cut_rules(&db, "M1"),
            vec![r(50, 3, true, false, None), r(100, 6, false, false, Some("V1/VC"))]
        );
        assert_eq!(min_cut_rules(&db, "M2"), vec![r(100, 4, true, false, Some("V1/VC"))]);
        assert!(min_cut_rules(&db, "V1").is_empty());
    }
}
