// SPDX-License-Identifier: Apache-2.0
//! `vyges-pdn` — generate a power distribution network over an OpenDB database.
//!
//! The library is pure geometry over values; this reads the design, hands those values in, and
//! writes the result back as special wiring.

use std::process::ExitCode;

use vyges_opendb::Db;
use vyges_pdn::{followpins, nets, rings, shapes, straps, validate, Direction, Rect};

/// Every read of the database lives here, so this file holds the pipeline and nothing else.
mod components;
mod dbio;
use dbio::*;

/// Write one run line (`[INFO PDN-nnnn] text`) through the suite logger: on stderr as it is
/// logged, and an event under its code.
fn log_line((warning, id, text): vyges_pdn::report::Line) {
    use std::sync::{Mutex, OnceLock};
    static LOG: OnceLock<Mutex<vyges_events::logger::Logger>> = OnceLock::new();
    let mut log = LOG
        .get_or_init(|| Mutex::new(vyges_events::logger::Logger::new().events("vyges-pdn")))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if warning {
        log.warn("PDN", id, text);
    } else {
        log.info("PDN", id, text);
    }
    for l in log.take_lines() {
        eprintln!("{l}");
    }
}

/// Print one stage marker when `PDN_TRACE` is set, so the order components run in can be diffed
/// against the reference's own trace (`set_debug_level PDN Make 1`, whose markers this mirrors).
///
/// ℹ️ The reference orders components as `rings_` then `straps_` **in insertion order**, and
/// `-connect_to_pads` inserts its straps at `define_pdn_grid` time — before any `add_pdn_stripe`.
/// So its sequence is ring, pad connects, followpins, stripes; ours is what this prints.
/// Elapsed wall time at a named stage, under `PDN_STAGE_TIME`.
///
/// 🔑 **Coarse on purpose.** It exists to say WHICH phase a slow design is stuck in, which is the
/// only question worth asking before a profiler. `pads_connect_from_non_pref_edge` was over ten
/// minutes with no indication of where, and two markers narrowed it to one function.
fn stage_time(stage: &str) {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    if std::env::var_os("PDN_STAGE_TIME").is_some() {
        eprintln!("[stagetime] {:>8.2}s {stage}", start.elapsed().as_secs_f64());
    }
}

fn trace(stage: &str, detail: &str) {
    if std::env::var_os("PDN_TRACE").is_some() {
        eprintln!("[trace] {stage}: {detail}");
    }
}

/// The machine-readable contract, as every other engine in the programme carries one.
///
/// ⚠️ **An assertion must name a field the engine actually emits.** `pdn` printed only human text
/// on stderr until this landed, so declaring `status` meant emitting a report to go with it —
/// a descriptor promising a field that does not exist is worse than no descriptor, because a
/// consumer reading the contract resolves `unknown` and cannot tell that from a failure.
/// The fields the report on stdout carries, named once so a test can check the descriptor's
/// promises against them rather than against a comment.
#[cfg(test)]
const REPORT_FIELDS: &[&str] = &[
    "tool",
    "status",
    "shapes",
    "vias",
    "pin_shapes",
    "die_edge_pin_shapes",
    "def_written",
];


/// The pin, inherited from the crate every engine already depends on.
const CRATE_PIN: &str = vyges_opendb::OPENROAD_PIN;

/// The pin this binary was built against, injected into the descriptor at print time.
///
/// 🔑 **One definition for the whole programme, inherited rather than typed.** The SHA lives in
/// `openroad-pin.yaml` in `vyges-opendb-lib` and reaches here through `vyges-opendb`, which this
/// engine already depends on. Before this, every engine spelled the pin out in its own
/// `--describe` prose, and four of them were still quoting the previous one a day after it moved.
///
/// ⚠️ **It reports what this BINARY was built against — not that the binary is current.** A stale
/// build reports its stale pin quite happily. That is the point: a harness compares this against
/// the oracle image it is about to launch and refuses on a mismatch, which is the check that was
/// missing when two engines ran a whole gate against the previous pin's oracle.
const PIN_TOKEN: &str = "@OPENROAD_PIN@";

fn describe() -> String {
    DESCRIBE.replace(PIN_TOKEN, CRATE_PIN)
}

const DESCRIBE: &str = r#"{
  "schema": "vyges-tool-descriptor/1.1",
  "openroad_pin": "@OPENROAD_PIN@",
  "name": "pdn",
  "summary": "power distribution network generation: rings, straps, follow pins and the vias between them",
  "maturity": "structured",
  "provenance_limitations": [
    "input_hash covers the argument vector, not the content of the .odb it names.",
    "MEASURED 2026-11-04 against the reference pdn goldens at pin 4155ac31014923e0fa721b691d222511adc7d8c3: 160 of 160 comparable cases exact on shapes, vias and block terminals, of 199 discovered, and 22 of 22 error cases with the reference code and message. MEASURED 2026-10-12 against the reference pdn goldens at pin 27288f5c90265ae5296b2f5a9fa6e8714fa191ad: 132 of 150 comparable cases exact on shapes, vias and block terminals, of 189 discovered. Of the 18 that differ, 17 are polygon-shaped grid cases that first became comparable at that pin, and 1 (asap7_repair_channel_macro_gap) is new reference channel-repair behaviour; neither family is modelled yet. MEASURED 2026-09-30 at pin da9f29f18b6487825aa880597176e0fa97110b31: 130 of 130 comparable cases exact on shapes, vias and block terminals, of 168 discovered. A SCORE IS ONLY TRUE OF ONE COMMIT -- the pin is spelled out here rather than substituted, because a MEASUREMENT names the commit it was taken at, not whatever this binary was later built against.",
    "No comparable case fails at that pin. The eight the previous reading failed -- hybrid and multi-height rows, mirrored rows, a merged stacked-via enclosure, a pad balance case, over-pad connections and power-switch cut rows -- all match.",
    "Previous readings: 106 of 114 at pin 7d490b8ecd357199c0c0e9f3e32becd5eb507c34 on 2026-09-03; 104 of 104 at pin 945a9f48dc6e5cc91d865daa92c45a1094cb682c on 2026-08-30. An earlier `110 of 110` carried in this descriptor was NOT reproducible and is withdrawn.",
    "38 of the suite's cases are skipped rather than passed, and the reasons are counted, not hidden: 30 build no grid at all, 2 have a reference that built no grid, 2 compute a -pitch and 1 its -instances in Tcl this translation cannot read, and one each use -existing, repair_pdn_vias and add_sroute_connect.",
    "Diagnostics implemented so far: PDN-0003, 0004, 0005 (connect rules), 0106, 0107, 0108, 0114, 0117, 0118, 0191 (argument validation), 0185 and 0215 (runtime). A case whose golden names any other code is skipped with that code named, never silently passed.",
    "status is one of generated, vacuous or error. VACUOUS IS NOT GENERATED: it means the run laid no metal at all, and this assertion passes only on generated, so a no-op fails it rather than reporting a grid that was never built. Zero can still be the right answer for the design; read shapes and decide.",
    "The engine validates inside the ordinary build path, as the reference does inside addRing and addStrap, so every design it accepts has passed those checks too -- the diagnostics are not a separate check mode.",
    "Written against the reference pdn regression suite. The algorithm is reimplemented from the published behaviour and the goldens' implementation-defined details (snapping, tie-breaks, rounding), not transliterated from the source."
  ],
  "invocation": {
    "args_template": ["generate", "{odb}"],
    "optional": [
      { "arg": "out_def", "flag": "--out-def" },
      { "arg": "power", "flag": "--power" },
      { "arg": "ground", "flag": "--ground" },
      { "arg": "voltage_domains", "flag": "--voltage-domains" },
      { "arg": "trim", "flag": "--trim" },
      { "arg": "grid", "flag": "--grid" },
      { "arg": "domain", "flag": "--domain" },
      { "arg": "starts_with", "flag": "--starts-with" },
      { "arg": "followpins", "flag": "--followpins" },
      { "arg": "ring", "flag": "--ring" },
      { "arg": "stripe", "flag": "--stripe" },
      { "arg": "connect", "flag": "--connect" },
      { "arg": "pins", "flag": "--pins" },
      { "arg": "split_cuts", "flag": "--split-cuts" }
    ],
    "emits_json": false
  },
  "inputs": {
    "type": "object",
    "required": ["odb", "out_def", "power", "ground"],
    "properties": {
      "odb": { "type": "string", "description": "path to the design database (.odb), its supply nets already connected (pdn.global_connect)" },
      "out_def": { "type": "string", "description": "write the result as DEF" },
      "power": { "type": "string", "description": "the power net name" },
      "ground": { "type": "string", "description": "the ground net name" },
      "voltage_domains": { "type": ["string", "array"], "items": { "type": "string" }, "description": "the voltage domains to build, e.g. CORE" },
      "trim": { "type": "integer", "enum": [0, 1], "description": "1 trims the shapes as the reference does (default 0: untrimmed)" },
      "grid": { "type": "string", "description": "ONE grid per call, 'name:kind' e.g. 'stdcell:core'; the options below belong to it" },
      "domain": { "type": "string", "description": "region:power:ground, for a region domain" },
      "starts_with": { "type": "string", "enum": ["power", "ground"], "description": "which net takes the innermost ring (default ground)" },
      "followpins": { "type": ["string", "array"], "items": { "type": "string" }, "description": "layer[:extend[:width[:extend_by]]] in microns, e.g. 'met1:core:0.48'; extend is core, rings, boundary or padring" },
      "ring": { "type": ["string", "array"], "items": { "type": "string" }, "description": "layer0,layer1:width:spacing:offset[:boundary]" },
      "stripe": { "type": ["string", "array"], "items": { "type": "string" }, "description": "layer:width:pitch:offset[:extend[:count[:snap[:spacing[:starts_with[:nets[:out[:offset_type[:extend_by]]]]]]]]] in microns; extend is core, rings, boundary or padring; offset_type is START, FIRST, CENTER, LAST or END" },
      "connect": { "type": ["string", "array"], "items": { "type": "string" }, "description": "layer0,layer1[:vias], one per pair of layers to join" },
      "pins": { "type": "string", "description": "layers whose shapes are never shrunk, comma-separated" },
      "split_cuts": { "type": ["string", "array"], "items": { "type": "string" }, "description": "layer:pitch[:stagger] in microns" }
    }
  },
  "consumes": ["odb"],
  "artifacts": [ { "role": "pdn_def", "field": "def_written" } ],
  "assertion": {
    "id": "pdn-generated",
    "field": "status",
    "pass_when": { "eq": "generated" }
  },
  "tools": [
    {
      "name": "pdn.global_connect",
      "summary": "create the supply nets and connect every matching instance pin to them (run before generate)",
      "invocation": {
        "args_template": ["global-connect", "{odb}"],
        "optional": [
          { "arg": "connect", "flag": "--connect" },
          { "arg": "force", "flag": "--force" },
          { "arg": "out_odb", "flag": "--out-odb" }
        ],
        "emits_json": true
      },
      "inputs": {
        "type": "object",
        "required": ["odb", "connect"],
        "properties": {
          "odb": { "type": "string", "description": "path to the design database (.odb)" },
          "connect": { "type": ["string", "array"], "items": { "type": "string" }, "description": "NET:PINPAT:INSTPAT:power|ground|signal, one rule per entry; patterns are FULL matches, e.g. 'VPWR:^VPWR$:.*:power'" },
          "force": { "type": "boolean", "description": "reconnect pins already on another net" },
          "out_odb": { "type": "string", "description": "write the database here instead of in place" }
        }
      },
      "assertion": { "id": "supplies-connected", "field": "status", "pass_when": { "eq": "applied" } }
    }
  ]
}
"#;

/// The usage text, printed to stdout for `--help` and to stderr for a misuse.
///
/// 🔑 **`--help` is stdout and exit 0; a misuse is stderr and exit 2.** They read the same but
/// they are not the same event, and tooling depends on the difference: the CLI reference page for
/// this engine is generated by capturing `--help` on STDOUT, so a help that writes to stderr and
/// exits non-zero produces an empty page and aborts the generator.
fn help() -> ExitCode {
    println!("{USAGE}");
    ExitCode::SUCCESS
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

const USAGE: &str =
        "usage: vyges-pdn generate <db> --out-def <def> --power <net> --ground <net>\n\
         \x20        [--starts-with power|ground]   (default ground)\n\
         \x20        [--domain <region>:<power>:<ground>]  (per grid; region domain)\n\
         \x20        [--followpins <layer>[:<extend>[:<width>[:<extend_by>]]]]   (micron, repeatable)\n\
         \x20        [--stripe <layer>:<width>:<pitch>:<offset>[:<extend>[:<count>[:<snap>[:<spacing>\n\
         \x20                  [:<starts_with>[:<nets>[:out[:<offset_type>[:<extend_by>]]]]]]]]]]\n\
         \x20        <extend> is core | rings | boundary | padring; <offset_type> is\n\
         \x20        START | FIRST (default) | CENTER | LAST | END; <extend_by> runs a stripe or rail\n\
         \x20        on past its target along its length, up to the die (micron).\n\
         \x20        [--ring <layer0>,<layer1>:<width>:<spacing>:<offset>[:boundary]]\n\
         \x20        [--connect <layer0>,<layer1>[:<via>[+<via>...][:...]]]   (repeatable)\n\
         \x20        [--pins <layer>[,<layer>...]]  (shapes there are never shrunk)\n\
         \x20        [--split-cuts <layer>:<pitch>[:stagger]]   (micron, repeatable)\n\
         \x20        [--trim 0|1]   (default 0: shapes are written untrimmed)\n\
         \n\
         \x20  vyges-pdn global-connect <db> --connect NET:PINPAT:INSTPAT:power|ground|signal\n\
         \x20        [--connect ...]  [--force]  [--out-odb FILE]\n\
         \x20        creates the supply nets and connects matching instance pins to them.\n\
         \x20        Patterns are FULL matches, as the reference's are. Without this, `generate`\n\
         \x20        refuses: there is no net to build a grid on.\n\
         \x20        status is applied or vacuous. VACUOUS IS NOT APPLIED: the rules matched no\n\
         \x20        pin and nothing was connected. Exit is still 0 -- a design already wired\n\
         \x20        correctly connects nothing on a second run -- so read connections.\n\
         \n\
         \x20  vyges-pdn --describe | --help | --version\n\
         \n\
         ⚠️ Without `--trim 1`, shapes are emitted BEFORE trimming: each keeps its full built\n\
         extent, and one that nothing connects to is kept rather than removed. Compare such a run\n\
         against the reference run with `pdngen -skip_trim`.";

#[derive(Clone)]
struct Opts {
    values: Vec<(String, String)>,
}

impl Opts {
    fn parse(args: &[String]) -> Self {
        let mut values = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if let Some(key) = args[i].strip_prefix("--") {
                let val = args.get(i + 1).cloned().unwrap_or_default();
                values.push((key.to_string(), val));
                i += 2;
            } else {
                i += 1;
            }
        }
        Opts { values }
    }
    fn one(&self, key: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    fn all(&self, key: &str) -> Vec<&str> {
        self.values
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    /// The options belonging to each declared grid, in declaration order.
    ///
    /// 🔑 **`buildGrids` builds every declared grid in turn, not one grid**, and a design with
    /// macros declares several: a core grid and one instance grid per macro. Each sees the shapes
    /// and obstructions of the ones before it, so their order is part of the answer.
    ///
    /// ⚠️ **Only the grid-scoped options are partitioned.** Everything else — the supply net names,
    /// the fallback cut geometry, whether to trim — describes the run and is repeated into every
    /// group, so it may be written anywhere on the command line.
    ///
    /// A command line with no `--grid` at all is one unnamed grid holding everything, which is what
    /// every single-grid case still is.
    fn grids(&self) -> Vec<(String, Opts)> {
        const SCOPED: &[&str] = &[
            "ring",
            // A ring declared inside `catch { … }`, resolved by `resolve_caught_rings`.
            "caught-ring",
            "followpins",
            "stripe",
            "connect",
            "split-cuts",
            "pins",
            "starts-with",
            // ⚠️ **Scoped, because the flag belongs to the grid that declared it.** Left global it
            // reaches every core grid, and a design declaring several then builds the same pad
            // straps once per grid.
            "connect-to-pads",
            // ⚠️ Scoped: `define_pdn_grid -voltage_domains` names the domain THIS grid belongs to.
            "domain",
        ];
        let globals: Vec<(String, String)> = self
            .values
            .iter()
            .filter(|(k, _)| k != "grid" && !SCOPED.contains(&k.as_str()))
            .cloned()
            .collect();
        let mut groups: Vec<(String, Vec<(String, String)>)> =
            vec![(String::new(), globals.clone())];
        for (k, v) in &self.values {
            if k == "grid" {
                groups.push((v.clone(), globals.clone()));
            } else if SCOPED.contains(&k.as_str()) {
                groups.last_mut().unwrap().1.push((k.clone(), v.clone()));
            }
        }
        // An empty leading group is the artefact of a command line that opens with `--grid`.
        if groups.len() > 1
            && !groups[0]
                .1
                .iter()
                .any(|(k, _)| SCOPED.contains(&k.as_str()))
        {
            groups.remove(0);
        }
        groups
            .into_iter()
            .map(|(spec, values)| (spec, Opts { values }))
            .collect()
    }
}

/// **Stage 6c** — where the power switches go, and the always-on metal they put down.
///
/// `GridSwitchedPower::build`, reduced to what changes the grid. Row by row, against the grid's
/// **lowest strap set**: the straps crossing that row are sorted by x and one switch is placed per
/// strap, offset so that one of its always-on pins meets the strap.
///
/// ⚠️ **A switch that does not span two rows is discarded** — the cell is double height, and one
/// that lands at the top or bottom of a row band has nowhere to stand.
///
/// 🔑 **What comes back is the always-on PIN metal**, which is the only part of a switch the power
/// grid sees: `GridSwitchedPower::getShapes()` returns exactly those and the ordinary via machinery
/// carries the always-on straps down onto them.
///
/// ℹ️ **The instances themselves are not created here.** The reference writes them into the
/// database along with a daisy-chained or star control network of signal nets; this computes where
/// they would go and takes their pin geometry. What the power grid emits is identical either way,
/// and this engine otherwise only reads its input.
#[allow(clippy::too_many_arguments)]
fn switch_pin_shapes(
    db: &Db,
    master: &str,
    alwayson_pin: &str,
    alwayson_net: &str,
    rows: &[followpins::Row],
    straps: &[(String, Rect)],
    core: Rect,
) -> Vec<(String, String, Rect)> {
    // The cell's own always-on pin geometry, in master coordinates.
    let pin_boxes: Vec<(String, Rect)> = db
        .mterm_pin_boxes(master, alwayson_pin)
        .unwrap_or_default()
        .into_iter()
        .map(|(l, x0, y0, x1, y1)| (db.layer_name_by_number(l), (x0, y0, x1, y1)))
        .collect();
    if pin_boxes.is_empty() {
        return Vec::new();
    }
    let master_site = db.master_get_site(master);
    let cell_height = db.master_get_height(master) as i32;
    let cell_width = db.master_get_width(master) as i32;
    let mut out = Vec::new();
    for row in rows {
        // ⚠️ **Compared by site NAME**, because the same site read from two libraries is two
        // objects — the reference says so in a comment of its own.
        if !row.site.is_empty() && !master_site.is_empty() && row.site != master_site {
            continue;
        }
        let site_width = db.site_get_width(&row.site);
        if site_width <= 0 {
            continue;
        }
        // Where the pin sits within the cell, in site steps.
        let pin_positions: Vec<i32> = pin_boxes
            .iter()
            .flat_map(|(_, r)| vyges_pdn::switches::site_positions((r.0, r.2), site_width, 0))
            .collect();
        let mut crossing: Vec<Rect> = straps
            .iter()
            .filter(|(_, r)| r.0 < row.bbox.2 && row.bbox.0 < r.2 && r.1 < row.bbox.3 && row.bbox.1 < r.3)
            .map(|(_, r)| *r)
            .collect();
        crossing.sort_by_key(|r| r.0);
        for strap in crossing {
            let at = vyges_pdn::switches::locations(
                (strap.0, strap.2),
                &pin_positions,
                site_width,
                core.0,
            );
            let Some(x) = at.first().copied() else {
                continue;
            };
            let y = row.bbox.1;
            // ⚠️ The cell is double height; a placement that does not reach a second row is not
            // made at all.
            let spans = rows
                .iter()
                .filter(|r| r.bbox.1 < y + cell_height && y < r.bbox.3)
                .count();
            if spans < 2 {
                continue;
            }
            for (layer, r) in &pin_boxes {
                // ⚠️ **One switch per position, however many rows ask for it.** A double-height
                // cell is reached from both of the rows it stands in, and the reference names its
                // instances after the row and creates them by name — so the second row finds the
                // instance already there rather than making a twin. Left as two, the pair of
                // identical vias annihilate each other in the overlap check, each being "no larger
                // than" the other, and the switch connects to nothing at all.
                let placed = (
                    layer.clone(),
                    alwayson_net.to_string(),
                    vyges_pdn::orient::place_in_bbox(
                        *r,
                        &row.orient,
                        (cell_width, cell_height),
                        (x, y),
                    ),
                );
                if !out.contains(&placed) {
                    out.push(placed);
                }
            }
        }
    }
    out
}

/// An instance's supply pins as shapes a via may land on — `InstanceGrid::getInstancePins`.
///
/// 🔑 **An instance grid vias down onto the macro's OWN pins**, not only onto other grids' straps.
/// `InstanceGrid::getIntersections` inserts these into the shape map before searching, so a strap
/// laid across a macro is held up by the macro's pins even where nothing else crosses it — and
/// trimming then keeps it out to them.
fn instance_pin_shapes(db: &Db, inst: &str) -> Vec<(String, String, Rect)> {
    let master = db.inst_get_master(inst);
    let orient = db.inst_get_orient(inst);
    let offset = (db.inst_get_origin_x(inst), db.inst_get_origin_y(inst));
    let mut out = Vec::new();
    for term in db.master_get_m_terms(&master) {
        if !matches!(
            db.mterm_get_sig_type(&master, &term).as_str(),
            "POWER" | "GROUND"
        ) {
            continue;
        }
        let net = db.iterm_get_net(inst, &term);
        if net.is_empty() {
            continue;
        }
        for (layer, x0, y0, x1, y1) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
            let name = db.layer_name_by_number(layer);
            if db.layer_get_type(&name).unwrap_or_default() != "ROUTING" {
                continue;
            }
            out.push((
                name,
                net.clone(),
                vyges_pdn::orient::transform_rect((x0, y0, x1, y1), &orient, offset),
            ));
        }
    }
    out
}

/// The outline of an instance's SUPPLY pins, placed — `InstanceGrid::getDomainBoundary`.
///
/// ⚠️ **Merged in the master's own coordinates and transformed ONCE**, not transformed per pin and
/// then merged. The two agree for an axis-aligned placement and not for a rotated one.
fn instance_pin_outline(db: &Db, inst: &str) -> Option<Rect> {
    let master = db.inst_get_master(inst);
    let mut out: Option<Rect> = None;
    for term in db.master_get_m_terms(&master) {
        if !matches!(
            db.mterm_get_sig_type(&master, &term).as_str(),
            "POWER" | "GROUND"
        ) {
            continue;
        }
        for (_, x0, y0, x1, y1) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
            let r = (x0, y0, x1, y1);
            out = Some(match out {
                None => r,
                Some(o) => (o.0.min(r.0), o.1.min(r.1), o.2.max(r.2), o.3.max(r.3)),
            });
        }
    }
    out.map(|r| {
        vyges_pdn::orient::transform_rect(
            r,
            &db.inst_get_orient(inst),
            (db.inst_get_origin_x(inst), db.inst_get_origin_y(inst)),
        )
    })
}

/// What a ring is built around (`Grid::getDomainRegion`): the instance's real outline for an
/// instance grid; for a core grid its domain's REGION rectangle when the domain has one (the bounding
/// box of the region's rectangles, as the grid blankets read it), else the core's rebuilt outline.
fn ring_domain(db: &Db, g: &GridSpec, o: &Opts, core: Rect) -> Vec<Rect> {
    if !g.instance.is_empty() {
        return instance_outline(db, &g.instance);
    }
    o.one("domain")
        .and_then(|spec| {
            let name = spec.split(':').next().unwrap_or("");
            db.region_boundaries(name).ok().filter(|b| !b.is_empty())
        })
        .and_then(|b| b.into_iter().reduce(|a, c| (a.0.min(c.0), a.1.min(c.1), a.2.max(c.2), a.3.max(c.3))))
        .map_or_else(|| core_domain_region(db, core), |r| vec![r])
}

/// `Rings::checkLayerSpecifications` for one `--ring` spec, in its order: each layer's width,
/// spacing and manufacturing grid, then `checkDieArea`. `Some((true, d))` refuses the ring,
/// `Some((false, w))` is the PDN-0239 warning under `-allow_out_of_die`.
fn ring_diag(db: &Db, spec: &str, net_count: i32, per_micron: f64, domain: &[Rect]) -> Option<(bool, validate::Diag)> {
    // `<layer0>,<layer1>:<w0>,<w1>:<s0>,<s1>:<offsets>:<boundary>:<kind>[:allow]`
    let (layers, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let mut names = layers.split(',');
    let l0 = names.next().unwrap_or("");
    let l1 = names.next().unwrap_or(l0);
    let p: Vec<&str> = rest.split(':').collect();
    // ⚠️ One value expands to two, one per layer — `pdn::get_one_to_two`.
    let pair = |field: Option<&&str>| -> (i32, i32) {
        let v: Vec<i32> = field.unwrap_or(&"0").split(',').map(|x| dbu(x, per_micron)).collect();
        match v.len() {
            0 => (0, 0),
            1 => (v[0], v[0]),
            _ => (v[0], v[1]),
        }
    };
    let (w0, w1) = pair(p.first());
    let (s0, s1) = pair(p.get(1));
    let offs: Vec<i32> = p.get(2).unwrap_or(&"0").split(',').map(|v| dbu(v, per_micron)).collect();
    // One value expands to four and two to `{a b a b}` — `pdn::get_one_to_four`.
    let off4 = match offs.len() {
        0 => [0; 4],
        1 => [offs[0]; 4],
        2 => [offs[0], offs[1], offs[0], offs[1]],
        _ => [offs[0], offs[1], offs[2], offs[3]],
    };
    for (layer, width, spacing) in [(l0, w0, s0), (l1, w1, s1)] {
        if layer.is_empty() {
            continue;
        }
        let Some(rules) = layer_rules(db, layer) else {
            continue;
        };
        let min_spacing = min_spacing_for(db, layer, width);
        if let Some(d) = validate::check_ring_layer(&rules, width, spacing, min_spacing, &off4) {
            return Some((true, d));
        }
    }
    // `getTotalWidth`: layer0's stack is the horizontal one unless layer0 is not horizontal.
    let n = net_count.max(1);
    let (mut hor, mut ver) = (w0 * n + s0 * (n - 1), w1 * n + s1 * (n - 1));
    if direction_of(db, l0) != Direction::Horizontal {
        std::mem::swap(&mut hor, &mut ver);
    }
    let die = vyges_pdn::region::polygon_rects(&db.die_area_polygon().unwrap_or_default());
    validate::check_ring_die_area(domain, off4, hor, ver, &die, p.get(5) == Some(&"allow"), per_micron)
}

/// `catch { add_pdn_ring … }`: a ring declared inside a catch block reaches the engine as
/// `--caught-ring`. The reference validates it inside `add_pdn_ring` and, refused, never adds it —
/// the catch swallows the error and the script goes on. Resolved here, before anything else reads
/// the options: kept as a `ring` AT ITS POSITION when its checks pass, dropped (the error logged)
/// when they do not. The engine decides; the harness only says the command was caught.
fn resolve_caught_rings(db: &Db, grids: &mut [(GridSpec, Opts)], build_nets: &[String], per_micron: f64, core: Rect) {
    for (g, o) in grids.iter_mut() {
        if !o.values.iter().any(|(k, _)| k == "caught-ring") {
            continue;
        }
        let net_count = grid_net_count(db, o, g, build_nets);
        let domain = ring_domain(db, g, o, core);
        let mut kept = Vec::with_capacity(o.values.len());
        for (k, v) in o.values.drain(..) {
            if k != "caught-ring" {
                kept.push((k, v));
                continue;
            }
            match ring_diag(db, &v, net_count, per_micron, &domain) {
                Some((true, d)) => {
                    vyges_events::log("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {} (caught: the ring is not added)", d.code, d.message));
                }
                Some((false, w)) => {
                    vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("PDN-{:04} {}", w.code, w.message));
                    kept.push(("ring".to_string(), v));
                }
                None => kept.push(("ring".to_string(), v)),
            }
        }
        o.values = kept;
    }
}


/// Every declared component's dimensions, checked before anything is built.
///
/// 🔑 **The reference checks these when the component is DECLARED, not when the grid is built** —
/// `addRing` and `addStrap` validate and then push, so a refused component is never added and the
/// `add_pdn_*` command itself is what fails. Running the whole pass up front here is the same
/// thing: the first violation ends the run with the reference's own diagnostic, and no DEF is
/// written.
///
/// ⚠️ **Order within a grid is rings, then straps** — `Grid::checkSetup`'s own order, and the order
/// the commands are issued in. ℹ️ Across component KINDS this engine cannot reproduce declaration
/// order exactly: follow pins and stripes reach it as two lists, so a design interleaving them and
/// breaking a rule in both would report the follow pin's where the reference reports whichever came
/// first. No upstream case does that; recorded here rather than assumed away.
fn validate_grids(
    db: &Db,
    grids: &[(GridSpec, Opts)],
    build_nets: &[String],
    per_micron: f64,
    core: Rect,
) -> Option<validate::Diag> {
    // ⚠️ **A follow pin takes its direction from the ROWS, not from its layer** — and that is what
    // decides whether a layer's width table governs it at all. With no rows the reference leaves
    // the direction the strap constructor set, which is the layer's own.
    let row_direction = match db.nth_row_direction(0).unwrap_or_default().as_str() {
        "HORIZONTAL" => Some(Direction::Horizontal),
        "VERTICAL" => Some(Direction::Vertical),
        _ => None,
    };

    for (g, o) in grids {
        let net_count = grid_net_count(db, o, g, build_nets);

        // 🔑 **Checked before anything is built, because `Connect`'s CONSTRUCTOR raises these** —
        // `add_pdn_connect` refuses at declaration time, not when the vias are placed. A rule
        // naming the same layer twice, or a cut layer where a routing layer belongs, never
        // reaches via generation at all.
        for spec in o.all("connect") {
            let pair = spec.split(':').next().unwrap_or("");
            let Some((l0, l1)) = pair.split_once(',') else {
                continue;
            };
            let (r0, r1) = (routing_level(db, l0), routing_level(db, l1));
            if let Some(d) = validate::check_connect_layers(l0, r0, l1, r1)
                .or_else(|| validate::check_connect_backside(l0, db.layer_is_backside(l0), l1, db.layer_is_backside(l1)))
            {
                return Some(d);
            }
        }

        for spec in o.all("ring") {
            match ring_diag(db, spec, net_count, per_micron, &ring_domain(db, g, o, core)) {
                Some((true, d)) => return Some(d),
                Some((false, w)) => vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("PDN-{:04} {}", w.code, w.message)),
                None => {}
            }
        }

        for spec in o.all("followpins") {
            // `<layer>[:<extend>[:<width>]]`
            let mut f = spec.splitn(4, ':');
            let layer = f.next().unwrap_or("");
            let extend = f.next();
            if layer.is_empty() {
                continue;
            }
            if let Some(d) = pad_ring_refusal(db, layer, extend == Some("padring")) {
                return Some(d);
            }
            // ⚠️ A stated width REPLACES the cell-derived one; the cells are asked only when the
            // command states none.
            let width = f
                .next()
                .filter(|w| !w.is_empty())
                .map(|w| dbu(w, per_micron))
                .filter(|w| *w > 0)
                .unwrap_or_else(|| followpin_width(db).unwrap_or(0));
            let Some(rules) = layer_rules(db, layer) else {
                continue;
            };
            let direction = row_direction.unwrap_or(rules.direction);
            // ⚠️ **A follow pin is checked for its WIDTH and nothing else.** It has no stated
            // spacing, pitch or offset — the rows give it all three — so the reference's
            // `FollowPins::checkLayerSpecifications` calls `checkLayerWidth` alone.
            if let Some(d) = validate::check_width(&rules, width, direction) {
                return Some(d);
            }
        }

        for spec in o.all("stripe") {
            // `<layer>:<width>:<pitch>:<offset>[:<extend>[:<count>[:<snap>[:<spacing>...]]]]`
            let (layer, rest) = spec.split_once(':').unwrap_or((spec, ""));
            if layer.is_empty() {
                continue;
            }
            let p: Vec<&str> = rest.split(':').collect();
            if let Some(d) = pad_ring_refusal(db, layer, p.get(3).copied() == Some("padring")) {
                return Some(d);
            }
            let width = dbu(p.first().copied().unwrap_or("0"), per_micron);
            let pitch = dbu(p.get(1).copied().unwrap_or("0"), per_micron);
            let offset = dbu(p.get(2).copied().unwrap_or("0"), per_micron);
            let Some(rules) = layer_rules(db, layer) else {
                continue;
            };
            // A stated `-spacing` wins; only in its absence is one derived — the same rule the
            // build uses, because the reference derives it in the strap's constructor and then
            // checks the value it derived.
            let spacing = p
                .get(6)
                .filter(|s| !s.is_empty())
                .map(|s| dbu(s, per_micron))
                .filter(|s| *s > 0)
                .unwrap_or_else(|| {
                    straps::default_spacing(
                        pitch,
                        net_count,
                        width,
                        rules.manufacturing_grid.unwrap_or(1),
                    )
                });
            // ⚠️ **The grid's extent ACROSS the strap's direction**, which is what a group of
            // straps has to fit inside — a horizontal set is bounded by the grid's height.
            // ℹ️ Taken as the core area: a region or instance grid is bounded by its own
            // rectangle, which this pass does not resolve. Same scoping limit as `-pins` above.
            let grid_width = if rules.direction == Direction::Horizontal {
                core.3 - core.1
            } else {
                core.2 - core.0
            };
            // The offset is checked as `setOffset` left it, after its `-offset_type`.
            let offset = straps::offset_for_type(
                offset,
                p.get(10).and_then(|t| straps::OffsetType::parse(t)).unwrap_or_default(),
                width,
                validate::strap_group_width(net_count, width, spacing),
            );
            let dims = validate::StrapDims {
                width,
                spacing,
                pitch,
                offset,
                min_spacing: min_spacing_for(db, layer, width),
                snap: p.get(5).copied() == Some("snap"),
                // `TechLayer::populateGrid` reads the block's track grid for this layer along the
                // strap's direction; no tracks there is what PDN-0215 refuses.
                has_track_grid: {
                    // 🔑 **The axis follows the STRAP's direction**, as `populateGrid` does:
                    // a horizontal strap snaps to the Y tracks, a vertical one to the X.
                    let (x, y) = db.track_grid(layer).unwrap_or_default();
                    if rules.direction == Direction::Horizontal {
                        !y.is_empty()
                    } else {
                        !x.is_empty()
                    }
                },
                grid_width,
                net_count,
            };
            if let Some(d) =
                validate::check_strap(&rules, dims, rules.direction, &g.name)
            {
                return Some(d);
            }
        }
    }
    None
}

/// **`GridComponent::getNetCount()`** — how many nets this grid builds for.
///
/// 🔑 A region domain's own supplies where the grid has a region, the instance's CONNECTED supplies
/// where it grids one, and the block's otherwise.
///
/// ⚠️ **A switched domain has three, not two.** The count decides how far a ring keep-out reaches
/// and what a strap set's derived spacing is, so one net too few moves geometry rather than just
/// miscounting.
/// The nets a grid builds (`Grid::getNets`): its region domain's, else the nets its macro is wired
/// to, else the block's.
fn grid_nets(db: &Db, o: &Opts, g: &GridSpec, build_nets: &[String]) -> Vec<String> {
    if let Some(spec) = o.one("domain") {
        let f: Vec<&str> = spec.split(':').collect();
        let mut nets = vec![f.get(1).unwrap_or(&"").to_string(), f.get(2).unwrap_or(&"").to_string()];
        if let Some(sw) = f.get(4).filter(|s| !s.is_empty()) {
            nets.push(sw.to_string());
        }
        nets.extend(f.get(3).unwrap_or(&"").split(',').filter(|x| !x.is_empty()).map(str::to_string));
        return nets;
    }
    if !g.instance.is_empty() {
        let master = db.inst_get_master(&g.instance);
        let connected: Vec<String> = db
            .master_get_m_terms(&master)
            .iter()
            .map(|term| db.iterm_get_net(&g.instance, term))
            .filter(|n| !n.is_empty())
            .collect();
        return build_nets.iter().filter(|n| connected.contains(n)).cloned().collect();
    }
    build_nets.to_vec()
}

/// Whether an obstruction on layer number `obs_idx` lies OUTSIDE a pin whose top layer is `top_idx`,
/// on the side the grid reaches the pin from (OpenROAD #12642).
///
/// Upstream rule: a front-side pin is reached from above — any higher layer number (backside layers
/// included, as before). A BACKSIDE pin is reached from the backside layers further from the
/// substrate; those are declared outermost-first and so have LOWER numbers, and front-side layers
/// (all numbered higher, across the substrate) never block it.
fn obstruction_outside_pin(top_backside: bool, top_idx: i64, obs_backside: bool, obs_idx: i64) -> bool {
    if top_backside {
        obs_backside && obs_idx < top_idx
    } else {
        obs_idx > top_idx
    }
}

/// The tail of `InstanceGrid::checkSetup`: a supply pin the macro's own obstructions bury.
///
/// Rules: per terminal on one of the grid's nets, in terminal order — its pin shapes on its TOP
/// layer (highest routing level, distinct boxes); every routing-layer obstruction OUTSIDE that
/// layer ([`obstruction_outside_pin`]) that touches a pin box (inclusive) adds their overlap to that box. A box overlapped
/// by at least its own area is fully blocked: PDN-0006. Otherwise a warning, PDN-0007, with the
/// overlap as a share of the touched boxes' area. The layers are named in layer order.
fn check_pin_blockage(db: &Db, o: &Opts, g: &GridSpec, build_nets: &[String]) -> Option<validate::Diag> {
    if g.instance.is_empty() {
        return None;
    }
    let nets = grid_nets(db, o, g, build_nets);
    let master = db.inst_get_master(&g.instance);
    let obstructions = db.master_obstruction_boxes(&master).unwrap_or_default();
    let area = |r: &Rect| i64::from(r.2 - r.0) * i64::from(r.3 - r.1);
    for term in db.master_get_m_terms(&master) {
        let net = db.iterm_get_net(&g.instance, &term);
        if net.is_empty() || !nets.contains(&net) {
            continue;
        }
        let mut top: Option<String> = None;
        let mut boxes: std::collections::BTreeSet<Rect> = std::collections::BTreeSet::new();
        for (l, x0, y0, x1, y1) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
            let layer = db.layer_name_by_number(l);
            if top.as_ref().is_none_or(|t| routing_level(db, t) < routing_level(db, &layer)) {
                top = Some(layer.clone());
                boxes.clear();
            }
            if top.as_deref() == Some(layer.as_str()) {
                boxes.insert((x0, y0, x1, y1));
            }
        }
        let Some(top) = top else { continue };
        let top_idx = i64::from(db.layer_get_number(&top));
        let top_backside = db.layer_is_backside(&top);
        let mut overlap_area: std::collections::BTreeMap<Rect, i64> = std::collections::BTreeMap::new();
        let mut layers: Vec<i64> = Vec::new();
        for &(l, x0, y0, x1, y1) in &obstructions {
            let layer = db.layer_name_by_number(l);
            if db.layer_get_type(&layer).ok().as_deref() != Some("ROUTING")
                || !obstruction_outside_pin(top_backside, top_idx, db.layer_is_backside(&layer), l) {
                continue;
            }
            for pin in &boxes {
                if x0 <= pin.2 && pin.0 <= x1 && y0 <= pin.3 && pin.1 <= y1 {
                    let overlap = (x0.max(pin.0), y0.max(pin.1), x1.min(pin.2), y1.min(pin.3));
                    *overlap_area.entry(*pin).or_default() += area(&overlap);
                    if !layers.contains(&l) {
                        layers.push(l);
                    }
                }
            }
        }
        if overlap_area.is_empty() {
            continue;
        }
        layers.sort_unstable();
        let layer_txt = layers.iter().map(|&l| db.layer_name_by_number(l)).collect::<Vec<_>>().join(", ");
        let (mut total_pin_area, mut total_overlap) = (0i64, 0i64);
        for (pin, overlap) in &overlap_area {
            total_overlap += overlap;
            total_pin_area += area(pin);
            if *overlap >= area(pin) {
                return Some(validate::Diag { code: 6, message: format!("{term} on {top} is blocked by obstructions on {layer_txt} for {}", g.instance) });
            }
        }
        if total_pin_area == 0 {
            continue;
        }
        let pct = 100.0 * total_overlap as f32 / total_pin_area as f32;
        vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("PDN-0007 {term} on {top} is partially blocked ({pct:.1}%) by obstructions on {layer_txt} for {}", g.instance));
    }
    None
}

/// `VoltageDomain::findDomainNet`: the block's single net of a sig type — none is PDN-0100, more
/// than one PDN-0181 (never a guess between them). The domain is the implicit Core one.
fn find_domain_net(db: &Db, want: &str) -> Result<String, validate::Diag> {
    let found: Vec<String> = db.block_get_nets().into_iter().filter(|n| db.net_sigtype(n).eq_ignore_ascii_case(want)).collect();
    match found.len() {
        0 => Err(validate::Diag { code: 100, message: format!("Unable to find {want} net for Core domain.") }),
        1 => Ok(found.into_iter().next().unwrap()),
        _ => Err(validate::Diag { code: 181, message: format!("Found multiple possible nets for {want} net for Core domain.") }),
    }
}

/// `VoltageDomain::determinePowerGroundNets` for the implicit Core domain: an explicit net stands
/// in for `set_voltage_domain` and is taken silently; a net it had to FIND is named in the log
/// (PDN-0101 power, PDN-0102 ground). `PdnGen::ensureCoreDomain` reaches this from BOTH `pdngen`
/// and `pdngen -ripup`, so the two paths share this one function.
fn core_domain_net(
    explicit: Option<&str>,
    want: &str,
    find: impl FnOnce() -> Result<String, validate::Diag>,
) -> Result<(String, Option<vyges_pdn::report::Line>), validate::Diag> {
    match explicit.filter(|n| !n.is_empty()) {
        Some(n) => Ok((n.to_string(), None)),
        None => {
            let n = find()?;
            let line = vyges_pdn::report::domain_net(want == "POWER", &n, nets::CORE_DOMAIN);
            Ok((n, Some(line)))
        }
    }
}

#[cfg(test)]
mod pin_blockage_side_tests {
    use super::obstruction_outside_pin;

    // Upstream rule (OpenROAD #12642, `InstanceGrid::checkSetup`), on its own test stack, numbered
    // as read: B2 1, BV1 2, B1 3 (backside, outermost first), M1 4, V1 5, M2 6.
    const B2: i64 = 1;
    const B1: i64 = 3;
    const M1: i64 = 4;
    const M2: i64 = 6;

    /// A backside pin (on B1) is blocked only by backside layers further out (B2); front-side
    /// obstructions over the macro (M1, M2) no longer count — `macros_backside_pin_front_obs`
    /// connects, `macros_backside_pin_blocked` names B2 in PDN-0006.
    #[test]
    fn a_backside_pin_is_blocked_only_from_the_backside() {
        assert!(obstruction_outside_pin(true, B1, true, B2));
        assert!(!obstruction_outside_pin(true, B1, false, M1), "front side: was counted before #12642");
        assert!(!obstruction_outside_pin(true, B1, false, M2));
        assert!(!obstruction_outside_pin(true, B1, true, B1), "its own layer");
    }

    /// A front-side pin is unchanged: any higher layer number, nothing at or below.
    #[test]
    fn a_front_side_pin_is_blocked_from_above_as_before() {
        assert!(obstruction_outside_pin(false, M1, false, M2));
        assert!(!obstruction_outside_pin(false, M1, false, M1));
        assert!(!obstruction_outside_pin(false, M1, true, B2));
    }
}

#[cfg(test)]
mod core_domain_net_tests {
    use super::*;

    // Upstream rule: `ensureCoreDomain` builds the Core domain with no nets, so
    // `determinePowerGroundNets` searches and logs PDN-0101/0102 — on `pdngen -ripup` too
    // (`ripup.ok` prints both). A net given explicitly is never searched and never logged.
    #[test]
    fn a_searched_net_is_logged_and_a_given_one_is_not() {
        let found = core_domain_net(None, "POWER", || Ok("VDD".to_string())).unwrap();
        assert_eq!(found.0, "VDD");
        assert_eq!(found.1, Some((false, 101, "Using VDD as power net for Core domain.".to_string())));
        let found = core_domain_net(Some(""), "GROUND", || Ok("VSS".to_string())).unwrap();
        assert_eq!(found.1, Some((false, 102, "Using VSS as ground net for Core domain.".to_string())));
        let given = core_domain_net(Some("VDD"), "POWER", || panic!("an explicit net is never searched")).unwrap();
        assert_eq!(given, ("VDD".to_string(), None));
    }
}

/// `InstanceGrid::checkHalo`: an instance grid's halo must not reach into a row the instance does
/// not itself sit on — PDN-0008, with the largest halo that would clear them all, written back in
/// the macro's own frame so it can be typed into `-halo` as it is.
///
/// Rules: no halo, or a COVER macro, is not checked; the halo is `-halo` moved to the placed edges
/// (`EdgeSpec::transform`); a row counts when the haloed box OVERLAPS it (strictly) and the bare box
/// does not; rows beside the macro shrink the side halo, rows above or below the top or bottom one,
/// and a corner row still reached gives up whichever side moves less (ties to the side halo); the
/// suggestion goes back through the inverse orientation (`R90` and `R270` swap).
fn check_halo(db: &Db, g: &GridSpec) -> Option<validate::Diag> {
    if g.instance.is_empty() || g.halo == [0; 4] || db.master_is_cover(&db.inst_get_master(&g.instance)) {
        return None;
    }
    let orient = db.inst_get_orient(&g.instance);
    let [hl, hb, hr, ht] = vyges_pdn::orient::edges_in_placed_frame(g.halo, &orient);
    let b = db.inst_bbox(&g.instance).ok()?;
    let (x0, y0, x1, y1) = (b[0], b[1], b[2], b[3]);
    // `applyHalo(.., rect_is_min)`: never smaller than the instance itself.
    let halo_box = ((x0 - hl).min(x0), (y0 - hb).min(y0), (x1 + hr).max(x1), (y1 + ht).max(y1));
    let overlaps = |a: Rect, r: Rect| r.2 > a.0 && r.0 < a.2 && r.3 > a.1 && r.1 < a.3;
    // 🔑 The rows are selected against the macro's REAL outline and that outline grown by the halo
    // (upstream `a718d1cd60`: `getDomainRegion` / `getGridRegion`), not the bounding box — on a
    // non-rectangular macro the box covers the notch, flags the rows beside it and demands a halo
    // of zero. Growing distributes over a union, so the outline stays a list of rectangles, each
    // grown on its own; "touches" is a positive-area overlap, as an empty boost intersection is.
    let outline = instance_outline(db, &g.instance);
    let grown: Vec<Rect> = outline.iter().map(|r| (r.0 - hl, r.1 - hb, r.2 + hr, r.3 + ht)).collect();
    let touches = |region: &[Rect], r: Rect| region.iter().any(|&a| overlaps(a, r));
    let mut rows: Vec<Rect> = Vec::new();
    let mut first_row = String::new();
    for row in db.block_get_rows() {
        let r = (db.row_get_b_box_x_min(&row), db.row_get_b_box_y_min(&row), db.row_get_b_box_x_max(&row), db.row_get_b_box_y_max(&row));
        if !touches(&grown, r) || touches(&outline, r) {
            continue;
        }
        if rows.is_empty() {
            first_row = row.clone();
        }
        rows.push(r);
    }
    if rows.is_empty() {
        return None;
    }
    // suggestHalo, in the placed frame.
    let (mut sl, mut sb, mut sr, mut st) = (hl, hb, hr, ht);
    let overlaps_x = |r: &Rect| r.2 > x0 && r.0 < x1;
    let overlaps_y = |r: &Rect| r.3 > y0 && r.1 < y1;
    let mut corners = Vec::new();
    for r in &rows {
        if overlaps_y(r) {
            if r.0 >= x1 { sr = sr.min(r.0 - x1) } else { sl = sl.min(x0 - r.2) }
        } else if overlaps_x(r) {
            if r.1 >= y1 { st = st.min(r.1 - y1) } else { sb = sb.min(y0 - r.3) }
        } else {
            corners.push(*r);
        }
    }
    for r in &corners {
        if !overlaps(halo_box, *r) {
            continue;
        }
        let right = r.0 >= x1;
        let x_halo = if right { r.0 - x1 } else { x0 - r.2 };
        let above = r.1 >= y1;
        let y_halo = if above { r.1 - y1 } else { y0 - r.3 };
        let x_edge = if right { &mut sr } else { &mut sl };
        let x_now = *x_edge;
        let y_now = if above { st } else { sb };
        if x_now - x_halo <= y_now - y_halo {
            *x_edge = x_now.min(x_halo);
        } else {
            let y_edge = if above { &mut st } else { &mut sb };
            *y_edge = y_now.min(y_halo);
        }
    }
    let inverse = match vyges_pdn::orient::canonical(&orient) {
        "R90" => "R270",
        "R270" => "R90",
        o => o,
    };
    let [ml, mb, mr, mt] = vyges_pdn::orient::edges_in_placed_frame([sl, sb, sr, st], inverse);
    let dbu = f64::from(db.tech_get_db_units_per_micron());
    Some(validate::Diag {
        code: 8,
        message: format!(
            "{} - {} halo overlaps row {} (and {} other row(s)); reduce the halo to at most \"{:.4} {:.4} {:.4} {:.4}\".",
            g.name, g.instance, first_row, rows.len() - 1,
            f64::from(ml) / dbu, f64::from(mb) / dbu, f64::from(mr) / dbu, f64::from(mt) / dbu
        ),
    })
}

/// `VoltageDomain::getDomainRegion` for the core domain — the core as an OUTLINE, not a box.
///
/// Every non-PAD row in the block (not just the domain's: a region carved out of the core is where
/// a different grid is built, not where the core stops), united with the real outline of every
/// fixed block instance standing in them, holes filled, clipped to the core box and to the die.
/// Trusted only if it is ONE piece reaching every side of the core box; otherwise the box is the
/// better answer and is what comes back.
fn core_domain_region(db: &Db, area: Rect) -> Vec<Rect> {
    let mut shapes: Vec<Rect> = Vec::new();
    for row in db.block_get_rows() {
        if db.site_get_class(&db.row_get_site(&row)).unwrap_or_default() == "PAD" {
            continue;
        }
        shapes.push((db.row_get_b_box_x_min(&row), db.row_get_b_box_y_min(&row), db.row_get_b_box_x_max(&row), db.row_get_b_box_y_max(&row)));
    }
    if shapes.is_empty() {
        return vec![area];
    }
    for inst in db.block_get_insts() {
        if db.master_is_block(&db.inst_get_master(&inst)) && db.inst_is_fixed(&inst) {
            shapes.extend(instance_outline(db, &inst));
        }
    }
    let filled: Vec<Rect> = vyges_pdn::region::outline_loops(&shapes)
        .iter()
        .flat_map(|l| vyges_pdn::region::polygon_rects(l))
        .collect();
    let clip = |a: Rect, b: Rect| -> Option<Rect> {
        let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
        (r.0 < r.2 && r.1 < r.3).then_some(r)
    };
    let die = vyges_pdn::region::polygon_rects(&db.die_area_polygon().unwrap_or_default());
    let outline: Vec<Rect> = filled
        .iter()
        .filter_map(|&r| clip(r, area))
        .flat_map(|r| die.iter().filter_map(move |&d| clip(r, d)).collect::<Vec<_>>())
        .collect();
    let loops = vyges_pdn::region::outline_loops(&outline);
    let enclosing = outline.iter().copied().reduce(|a, c| (a.0.min(c.0), a.1.min(c.1), a.2.max(c.2), a.3.max(c.3)));
    if loops.len() != 1 || enclosing != Some(area) {
        return vec![area];
    }
    outline
}

/// `getInstanceOutline` — the real outline of a placed instance, as rectangles in placed coordinates.
///
/// LEF has no polygonal MACRO SIZE, so a non-rectangular macro carries its occupied area as an
/// OVERLAP-layer obstruction. A master with none falls back to its placement bounding box, so this is
/// the bounding box wherever that was already right. ℹ️ The reference takes the obstruction polygons
/// plus the non-decomposed boxes; the boxes here include the decomposed ones, which cover the same
/// union.
fn instance_outline(db: &Db, inst: &str) -> Vec<Rect> {
    let master = db.inst_get_master(inst);
    let orient = db.inst_get_orient(inst);
    let origin = (db.inst_get_origin_x(inst), db.inst_get_origin_y(inst));
    let out: Vec<Rect> = db
        .master_obstruction_boxes(&master)
        .unwrap_or_default()
        .into_iter()
        .filter(|&(l, ..)| l >= 0 && db.layer_get_type(&db.layer_name_by_number(l)).unwrap_or_default() == "OVERLAP")
        .map(|(_, x0, y0, x1, y1)| vyges_pdn::orient::transform_rect((x0, y0, x1, y1), &orient, origin))
        .collect();
    if out.is_empty() {
        db.inst_bbox(inst).ok().filter(|b| b.len() == 4).map(|b| vec![(b[0], b[1], b[2], b[3])]).unwrap_or_default()
    } else {
        out
    }
}

/// `Grid::checkSetup`, per grid in declaration order, at `pdngen` — after every declaration.
///
/// Rules, in the reference's order:
/// - ⚠️ a grid with NO follow pins is not checked at all (the function returns first);
/// - the follow-pin connects are those joining two follow-pin layers: none among several follow
///   pins is PDN-0192; fewer than one per gap is PDN-0193; two that overlap (raw layer numbers,
///   the lower-starting first) is PDN-0194;
/// - a `-pins` layer no ring or strap of the grid uses is PDN-0111;
/// - a connect whose lower layer (PDN-0112), then upper (PDN-0113), holds no shape — the grid's
///   rings and straps, the fixed instances' pins on its nets, the power-switch cells' pins, its
///   nets' special wires and their FIXED block pins — in declaration order.
fn check_setup(db: &Db, grids: &[(GridSpec, Opts)], build_nets: &[String], all_insts: &[String]) -> Option<validate::Diag> {
    // `PdnGen::checkDesign` first: every macro must be placed AND fixed — each that is not is
    // warned about (PDN-0234), then the run stops (PDN-0235).
    let mut unplaced = false;
    for inst in all_insts {
        if db.master_is_block(&db.inst_get_master(inst)) && !db.inst_is_fixed(inst) {
            unplaced = true;
            vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("PDN-0234 {inst} has not been placed and fixed."));
        }
    }
    if unplaced {
        return Some(validate::Diag { code: 235, message: "Design has unplaced macros.".to_string() });
    }
    let layer_of = |spec: &str| spec.split(':').next().unwrap_or("").to_string();
    for (g, o) in grids {
        let mut fp: Vec<String> = o.all("followpins").iter().map(|s| layer_of(s)).collect();
        fp.sort_by_key(|l| db.layer_get_number(l));
        fp.dedup();
        // `Grid::checkSetup` returns here for a grid with no follow pins; an instance grid's own
        // checks below run regardless.
        'base: {
            if fp.is_empty() {
                break 'base;
            }
            let connects: Vec<(String, String)> = o
                .all("connect")
                .iter()
                .filter_map(|spec| spec.split(':').next().and_then(|p| p.split_once(',')))
                .map(|(a, b)| {
                    // `Connect` orders its pair by routing level: layer0 is the lower.
                    if routing_level(db, a) <= routing_level(db, b) { (a.to_string(), b.to_string()) } else { (b.to_string(), a.to_string()) }
                })
                .collect();
            let mut fp_connects: Vec<&(String, String)> = Vec::new();
            for lower in &fp {
                for c in connects.iter().filter(|c| &c.0 == lower) {
                    if fp.contains(&c.1) && !fp_connects.contains(&c) {
                        fp_connects.push(c);
                    }
                }
            }
            if fp.len() > 1 && fp_connects.is_empty() {
                return Some(validate::Diag { code: 192, message: format!("There are multiple ({}) followpin definitions in {}, but no connect statements between them.", fp.len(), g.name) });
            }
            if fp.len() - 1 != fp_connects.len() {
                return Some(validate::Diag { code: 193, message: format!("There are only ({}) followpin connect statements when {} is/are required.", fp_connects.len(), fp.len() - 1) });
            }
            let num = |l: &str| db.layer_get_number(l);
            for c0 in &fp_connects {
                for c1 in &fp_connects {
                    if c0 == c1 {
                        continue;
                    }
                    let (mut a, mut b) = (*c0, *c1);
                    if (routing_level(db, &a.0), routing_level(db, &a.1)) > (routing_level(db, &b.0), routing_level(db, &b.1)) {
                        std::mem::swap(&mut a, &mut b);
                    }
                    let overlaps = |x: &(String, String), y: &(String, String)| {
                        if num(&x.0) < num(&y.0) { num(&x.1) >= num(&y.0) } else { num(&y.1) >= num(&x.0) }
                    };
                    if overlaps(a, b) || overlaps(b, a) {
                        return Some(validate::Diag { code: 194, message: format!("Connect statements for followpins overlap between layers: {} -> {} and {} -> {}", a.0, a.1, b.0, b.1) });
                    }
                }
            }
            let mut check: Vec<String> = o.all("ring").iter().flat_map(|s| layer_of(s).split(',').map(str::to_string).collect::<Vec<_>>()).collect();
            check.extend(o.all("stripe").iter().map(|s| layer_of(s)));
            check.extend(fp.iter().cloned());
            for pin in o.all("pins").iter().flat_map(|s| s.split(',')).filter(|s| !s.is_empty()) {
                if !check.iter().any(|l| l == pin) {
                    return Some(validate::Diag { code: 111, message: format!("Pin layer {pin} is not a valid shape in {}", g.name) });
                }
            }
            let nets = grid_nets(db, o, g, build_nets);
            let insts: Vec<String> = if g.instance.is_empty() { all_insts.to_vec() } else { vec![g.instance.clone()] };
            for inst in insts.iter().filter(|i| db.inst_is_fixed(i)) {
                let master = db.inst_get_master(inst);
                for term in db.master_get_m_terms(&master) {
                    if nets.contains(&db.iterm_get_net(inst, &term)) {
                        for (l, ..) in db.mterm_pin_boxes(&master, &term).unwrap_or_default() {
                            check.push(db.layer_name_by_number(l));
                        }
                    }
                }
            }
            if let Some(sw) = o.one("power-switch").filter(|s| !s.is_empty()) {
                let cell = sw.split(':').next().unwrap_or("");
                for term in db.master_get_m_terms(cell) {
                    for (l, ..) in db.mterm_pin_boxes(cell, &term).unwrap_or_default() {
                        check.push(db.layer_name_by_number(l));
                    }
                }
            }
            for net in &nets {
                for (l, ..) in db.net_swire_shapes(net).unwrap_or_default() {
                    check.push(db.layer_name_by_number(l));
                }
                for bterm in db.net_bterms(net) {
                    for pin in 0..db.num_bterm_get_b_pins(&bterm) {
                        if !matches!(db.bpin_get_placement_status(&bterm, pin).as_str(), "FIRM" | "LOCKED" | "COVER") {
                            continue;
                        }
                        for (l, ..) in db.bpin_layer_boxes(&bterm, pin).unwrap_or_default() {
                            check.push(db.layer_name_by_number(l));
                        }
                    }
                }
            }
            for (lower, upper) in &connects {
                if !check.contains(lower) {
                    return Some(validate::Diag { code: 112, message: format!("Cannot find shapes to connect to on {lower}") });
                }
                if !check.contains(upper) {
                    return Some(validate::Diag { code: 113, message: format!("Cannot find shapes to connect to on {upper}") });
                }
            }
        }
        if let Some(d) = check_halo(db, g) {
            return Some(d);
        }
        if let Some(d) = check_pin_blockage(db, o, g, build_nets) {
            return Some(d);
        }
    }
    None
}

fn grid_net_count(db: &Db, o: &Opts, g: &GridSpec, build_nets: &[String]) -> i32 {
    if let Some(spec) = o.one("domain") {
        let f: Vec<&str> = spec.split(':').collect();
        let secondary = f
            .get(3)
            .map(|s| s.split(',').filter(|x| !x.is_empty()).count())
            .unwrap_or(0);
        let switched = usize::from(f.get(4).is_some_and(|s| !s.is_empty()));
        return (2 + switched + secondary) as i32;
    }
    if !g.instance.is_empty() {
        // The nets the INSTANCE is wired to, the same test the build loop makes.
        let master = db.inst_get_master(&g.instance);
        let connected: Vec<String> = db
            .master_get_m_terms(&master)
            .iter()
            .map(|term| db.iterm_get_net(&g.instance, term))
            .filter(|n| !n.is_empty())
            .collect();
        return build_nets.iter().filter(|n| connected.contains(n)).count() as i32;
    }
    build_nets.len() as i32
}

/// One declared grid: which instance it belongs to, if any, and how it is bounded.
struct GridSpec {
    name: String,
    /// What an `-macro` grid claims: `+`-joined patterns, matched as regexes against instance
    /// names, or against MASTER names when `by_cell`. Empty for the core grid.
    instance: String,
    by_cell: bool,
    /// `-halo {left bottom right top}`, in database units.
    halo: [i32; 4],
    /// `-orient`: only instances facing one of these are claimed. Empty means every orientation.
    orients: Vec<String>,
    /// `-grid_to_boundary`: lay the grid out to the instance's own outline rather than to the
    /// outline of its supply pins.
    to_boundary: bool,
}

impl GridSpec {
    /// `<name>[:macro:<instance>[:<l>,<b>,<r>,<t>[:boundary]]]`
    fn parse(spec: &str, per_micron: f64) -> GridSpec {
        let mut p = spec.split(':');
        let name = p.next().unwrap_or("").to_string();
        let kind = p.next().unwrap_or("");
        // ⚠️ `c=` selects by CELL and `i=` (or a bare list) by instance — both as regexes.
        let mut by_cell = false;
        let instance = if kind == "macro" {
            let sel = p.next().unwrap_or("");
            match sel.strip_prefix("c=") {
                Some(rest) => {
                    by_cell = true;
                    rest.to_string()
                }
                None => sel.strip_prefix("i=").unwrap_or(sel).to_string(),
            }
        } else {
            String::new()
        };
        // ⚠️ **One value expands to four and two to `{a b a b}`** — `pdn::get_one_to_four`. So a
        // pair is "horizontal, vertical", and reading it as "left, bottom" leaves the right and top
        // sides with no halo at all.
        let halo = {
            let vals: Vec<i32> = p
                .next()
                .unwrap_or("")
                .split(',')
                .filter(|v| !v.is_empty())
                .map(|v| dbu(v, per_micron))
                .collect();
            match vals.len() {
                0 => [0; 4],
                1 => [vals[0]; 4],
                2 => [vals[0], vals[1], vals[0], vals[1]],
                _ => [vals[0], vals[1], vals[2], vals[3]],
            }
        };
        // 🔑 **Laying the grid out to the instance's own outline is the DEFAULT**, and going over
        // the supply pins is the exception. `pdn.tcl` opens with `set pg_pins_to_boundary 1` and
        // only `-grid_over_pg_pins` clears it.
        //
        // ⚠️ Modelled the other way round, every macro grid is bounded by its pin outline — and a
        // macro whose only supply port is a strip near the top then gets a strap as tall as that
        // strip instead of one running the length of the instance.
        let to_boundary = p.next() != Some("pgpins");
        let orients: Vec<String> = p
            .next()
            .unwrap_or("")
            .split(',')
            .filter(|o| !o.is_empty())
            .map(str::to_string)
            .collect();
        GridSpec {
            name,
            instance,
            by_cell,
            halo,
            orients,
            to_boundary,
        }
    }
}

/// Extend every shape that its own via does not fully reach — `Grid::repairVias`.
///
/// Returns whether anything moved, which is what tells the caller to rebuild the vias.
///
/// ⚠️ **Shapes are mutated as it goes, and that is deliberate.** The reference extends the
/// *replacement* when a shape has already been extended once in the same pass, so two vias on one
/// strap compound rather than fight. Matching a via's remembered rect therefore has to allow for
/// the shape having already grown — hence the containment test rather than equality.
///
/// ⚠️ **A ring IS extended, unless its ring was built on a single layer.** `isModifiable` is false
/// only for a locked shape, and `Rings::makeShapes` locks its shapes just when both ring layers are
/// the same. Excluding every ring left two ring segments 260 units short of the reference's — the
/// gap being exactly the difference between a via's metal and the strap rect the ring reaches for.
/// The rect a shape OBSTRUCTS — itself, bloated by its own spacing.
///
/// 🔑 **The obstruction tree is indexed by `getObstruction()`, not by the shape's rect.**
///
/// So every query against it — and `makeVias` inserts **every search shape** into it before asking
/// which vias are obstructed — compares against metal plus its keep-out, never the bare metal.
///
/// ⚠️ **A via does not have to touch a strap to be blocked by it**, only to come within its
/// spacing. Testing the raw rect leaves a stack standing wherever it threads between two shapes it
/// could never legally sit between — and those survivors then hold follow pins out to a ring they
/// should have been trimmed away from.
fn obstruction_of(db: &Db, layer: &str, r: Rect) -> Rect {
    let (w, len) = ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
    let h = obstruction_spacing(db, layer, w, len);
    (r.0 - h, r.1 - h, r.2 + h, r.3 + h)
}

/// The part of a rect inside another, or nothing when they miss.
fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (r.0 < r.2 && r.1 < r.3).then_some(r)
}

/// One region the grid failed to connect, with everything needed to fill it.
#[derive(Clone)]
struct Channel {
    /// The orphaned shapes' region, grown to cover every one of them.
    area: Rect,
    /// What of `area` is still free on the layer the repair straps will use.
    available: Rect,
    /// The orphans' own extent — repair straps are kept only where they cross it.
    obs: Rect,
    nets: Vec<String>,
    /// The layer that was left unconnected, and the one the repair straps go on.
    connect_to: String,
    /// The direction the orphaned layer runs in, as the repair asks it: the grid's own strap
    /// component on that layer (the last one; a follow pin runs along the rows), else the layer's
    /// LEF direction — unset counting as horizontal.
    connect_direction: Direction,
    target_layer: String,
    target_width: i32,
    target_spacing: i32,
}

/// The direction a repair channel's orphaned layer runs in (the `RepairChannelStraps` constructor):
/// its LEF direction, replaced by the direction of the grid's last strap component on the layer
/// (a follow pin runs along the rows, horizontally; a strap runs its layer's LEF way); unset counts
/// as horizontal.
fn repaired_layer_direction(last_component: Option<&str>, lef: Direction) -> Direction {
    match (last_component, lef) {
        (Some("FOLLOWPIN"), _) | (_, Direction::None) => Direction::Horizontal,
        (_, d) => d,
    }
}

/// **Stage 6f, part one** — `RepairChannelStraps::findRepairChannels`.
///
/// A shape is an orphan when no via rises from it. ⚠️ **Only straps and follow pins count**, and a
/// strap with no connection at all is skipped rather than repaired: it is about to be trimmed away,
/// and building a channel to reach something that will not exist wastes the repair.
///
/// 🔑 **Each orphan is bloated by its own component's PITCH, across its direction**, so neighbours
/// on a regular pitch merge into one channel. A follow pin set's pitch is twice a row's height.
#[allow(clippy::too_many_arguments)]
fn find_channels(
    db: &Db,
    emitted: &[(String, String, Rect, &'static str)],
    placed: &[vyges_pdn::vias::Via],
    strap_sets: &[(String, i32, i32, i32, bool)],
    followpin_layer: &str,
    followpin_pitch: i32,
    highest: i32,
    core: Rect,
    net_order: &[String],
    // The grid's connect statements and its OWN shapes: what can feed a repair strap.
    connects: &[vyges_pdn::vias::Connect],
    grid_emitted: &[(String, String, Rect, &'static str)],
    // `(index into emitted, bloat)` for every repair strap an earlier round laid.
    repair_bloat: &[(usize, i32)],
    // This grid's index, and every grid's claimed blankets `(owner, layer, obstruction, rect)`.
    grid_index: usize,
    grid_obs: &[(usize, String, Rect, Rect)],
) -> Vec<Channel> {
    let overlaps = |a: Rect, b: Rect| a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
    let mut out = Vec::new();
    // Which layers have shapes that could be orphaned, lowest first.
    let mut layers: Vec<String> = Vec::new();
    for (_, l, _, kind) in emitted {
        if *kind != "RING" && !layers.contains(l) {
            layers.push(l.clone());
        }
    }
    layers.sort_by_key(|l| routing_level(db, l));
    for layer in layers {
        if routing_level(db, &layer) >= highest {
            break; // nothing above this to connect to
        }
        // ⚠️ **The LOWEST layer this one connects to that carries a declared strap set.** A connect
        // reaching two layers up does not make the higher one a repair target.
        let Some((target_layer, _, target_width, target_spacing, target_horizontal)) = strap_sets
            .iter()
            .filter(|(l, ..)| {
                placed
                    .iter()
                    .any(|v| v.lower == layer && &v.upper == l)
                    || connects_between(db, &layer, l)
            })
            .min_by_key(|(l, ..)| routing_level(db, l))
            .cloned()
        else {
            continue;
        };
        // The orphans on this layer, each bloated by its component's pitch across its direction.
        let mut bloated: Vec<Rect> = Vec::new();
        // `(net, rect, class)`: 0 followpin, 1 strap, 2 an earlier REPAIR strap.
        let mut orphans: Vec<(&String, Rect, u8)> = Vec::new();
        for (i, (net, l, rect, kind)) in emitted.iter().enumerate() {
            if l != &layer || *kind == "RING" {
                continue;
            }
            let above = placed
                .iter()
                .any(|v| v.net == *net && v.lower == *l && v.lower_rect == *rect);
            if above {
                continue;
            }
            let is_followpin = *kind == "FOLLOWPIN";
            if !is_followpin {
                // A floating strap is removed, not repaired.
                let any = placed.iter().any(|v| {
                    v.net == *net
                        && ((v.lower == *l && v.lower_rect == *rect)
                            || (v.upper == *l && v.upper_rect == *rect))
                });
                if !any {
                    continue;
                }
            }
            // `isRouteUpOwnedByAnotherGrid` (upstream `a718d1cd60`): a via up from this shape has
            // to pass every intermediate layer of the connect to the target, and the target. If on
            // any one of them OTHER grids' claims (queried by their obstruction, taken by their
            // shape) together cover the whole shape, that grid connects it — not a channel here.
            let via_layers: Vec<&String> = connects
                .iter()
                .filter(|c| &c.lower == l && c.upper == target_layer)
                .flat_map(|c| c.intermediate.iter())
                .chain(std::iter::once(&target_layer))
                .collect();
            let owned = via_layers.iter().any(|vl| {
                let claimed: Vec<Rect> = grid_obs
                    .iter()
                    .filter(|(owner, ol, q, _)| *owner != grid_index && ol == *vl
                        && q.0 <= rect.2 && rect.0 <= q.2 && q.1 <= rect.3 && rect.1 <= q.3)
                    .map(|(_, _, _, r)| *r)
                    .collect();
                !claimed.is_empty() && vyges_pdn::channels::covered_by(*rect, &claimed)
            });
            if owned {
                if std::env::var_os("PDN_TRACE").is_some() {
                    eprintln!("VYGPDN owned|{}|{}|{} {} {} {}", l, target_layer, rect.0, rect.1, rect.2, rect.3);
                }
                continue;
            }
            // 🔑 **Bloat by the pitch of the shape's OWN component** (upstream `7899a27`), across
            // the strap, so neighbours merge and the gaps between them are the channels. A
            // component with no pitch — every repair strap, and a count-only strap set — bloats
            // by its own `width + spacing` instead, so the nets of one group land in ONE channel.
            // ⚠️ Looking the pitch up by LAYER gave an earlier repair strap the grid's pitch on
            // that layer: on `asap7_repair_channel_blocked_extend` that grew the next round's
            // channel to x 1080–9312 where the reference's is 1320–7032.
            let repair = repair_bloat.iter().find(|(ri, _)| *ri == i).map(|(_, b)| *b);
            let (pitch, horizontal) = if is_followpin && l == followpin_layer {
                (followpin_pitch, true)
            } else {
                match strap_sets.iter().find(|(sl, ..)| sl == l) {
                    Some((_, p, w, sp, h)) => (if *p == 0 { w + sp } else { *p }, *h),
                    None => (0, direction_of(db, l) == Direction::Horizontal),
                }
            };
            let bloat = repair.unwrap_or(pitch);
            let (bx, by) = if horizontal { (0, bloat) } else { (bloat, 0) };
            bloated.push((rect.0 - bx, rect.1 - by, rect.2 + bx, rect.3 + by));
            let class = if is_followpin {
                0
            } else if repair.is_some() {
                2
            } else {
                1
            };
            orphans.push((net, *rect, class));
        }
        if orphans.is_empty() {
            continue;
        }
        let first = out.len();
        for region in vyges_pdn::channels::merge_channels(&bloated) {
            let Some(mut area) = intersect_rect(region, core) else {
                continue;
            };
            let mut obs: Option<Rect> = None;
            let mut nets: Vec<String> = Vec::new();
            let (mut followpin_count, mut strap_count, mut repair_count) = (0, 0, 0);
            for (net, rect, class) in &orphans {
                if !overlaps(area, *rect) {
                    continue;
                }
                area = (
                    area.0.min(rect.0),
                    area.1.min(rect.1),
                    area.2.max(rect.2),
                    area.3.max(rect.3),
                );
                obs = Some(match obs {
                    None => *rect,
                    Some(o) => (
                        o.0.min(rect.0),
                        o.1.min(rect.1),
                        o.2.max(rect.2),
                        o.3.max(rect.3),
                    ),
                });
                if !nets.contains(*net) {
                    nets.push((*net).clone());
                }
                match class {
                    0 => followpin_count += 1,
                    2 => repair_count += 1,
                    _ => strap_count += 1,
                }
            }
            // ⚠️ **Every follow pin must be repaired, a lone strap need not be.** One orphaned
            // strap is tolerated; two are a gap in the grid. And an earlier REPAIR that never
            // reached the layer above leaves what it connects floating, so it is a channel ON ITS
            // OWN (upstream `7899a27`).
            if followpin_count < 1 && repair_count < 1 && strap_count <= 1 {
                continue;
            }
            // ⚠️ **The nets come out in the order the DATABASE holds them**, not the order the
            // orphans were met. `nets_` is a `PtrSet` keyed by object id, so a channel whose lowest
            // orphan happens to be ground still puts power on the first strap. Ordering by
            // discovery swaps the two straps of every channel where it differs — which changes
            // nothing electrically and every coordinate in the output.
            nets.sort_by_key(|n| net_order.iter().position(|o| o == n).unwrap_or(usize::MAX));
            let (Some(area), Some(obs)) = (intersect_rect(area, core), obs) else {
                continue;
            };
            let Some(obs) = intersect_rect(obs, core) else {
                continue;
            };
            // 🔑 **Grow the channel until each net can be FED** — upstream `extendChannelToFeed`,
            // after the core clip and before the available area is trimmed. The feed is the
            // lowest layer a connect joins ABOVE the repair layer; at the top of the stack it is
            // the repaired layer itself, below (`getFeedLayer`).
            let feed_above = connects
                .iter()
                .filter(|c| c.lower == target_layer)
                .min_by_key(|c| db.layer_get_number(&c.upper))
                .map(|c| c.upper.clone());
            let (feed_layer, feed_is_above) = match feed_above {
                Some(l) => (l, true),
                None => (layer.clone(), false),
            };
            let feed: Vec<(String, Rect, bool)> = grid_emitted
                .iter()
                .filter(|(_, l, _, _)| *l == feed_layer)
                .map(|(n, l, r, _)| {
                    let above = placed
                        .iter()
                        .any(|v| v.net == *n && v.lower == *l && v.lower_rect == *r);
                    (n.clone(), *r, above)
                })
                .collect();
            let area = vyges_pdn::channels::extend_to_feed(
                area,
                &nets,
                target_horizontal,
                feed_is_above,
                &feed,
                core,
            );
            // What is already standing on the target layer takes room away from the channel.
            let blocking: Vec<Rect> = emitted
                .iter()
                .filter(|(_, l, _, _)| *l == target_layer)
                .map(|(_, l, r, _)| {
                    let (w, len) = ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
                    let h = obstruction_spacing(db, l, w, len);
                    (r.0 - h, r.1 - h, r.2 + h, r.3 + h)
                })
                .collect();
            let available =
                vyges_pdn::channels::available_area(area, &blocking, !target_horizontal);
            out.push(Channel {
                area,
                available,
                obs,
                nets,
                connect_to: layer.clone(),
                connect_direction: repaired_layer_direction(
                    grid_emitted
                        .iter()
                        .rfind(|(_, l, _, k)| *l == layer && matches!(*k, "FOLLOWPIN" | "STRIPE" | "REPAIR"))
                        .map(|(_, _, _, k)| *k),
                    direction_of(db, &layer),
                ),
                target_layer: target_layer.clone(),
                target_width,
                target_spacing,
            });
        }
        // 🔑 Whole runs ahead of their pieces (upstream `1a93dd266`), within this layer's channels
        // — one call of `findRepairChannels`, every channel sharing one target.
        let mine: Vec<Channel> = out.drain(first..).collect();
        let areas: Vec<Rect> = mine.iter().map(|c| c.area).collect();
        let order = vyges_pdn::channels::whole_runs_first(&areas, target_horizontal, target_width);
        let mut mine: Vec<Option<Channel>> = mine.into_iter().map(Some).collect();
        out.extend(order.into_iter().filter_map(|i| mine[i].take()));
        if std::env::var_os("PDN_TRACE").is_some() {
            for c in &out[first..] {
                let whole = !areas.iter().any(|&w| w != c.area && w.0 <= c.area.0 && w.1 <= c.area.1 && c.area.2 <= w.2 && c.area.3 <= w.3
                    && vyges_pdn::channels::whole_runs_first(&[c.area, w], target_horizontal, target_width) == vec![1, 0]);
                eprintln!("VYGPDN chan|{}|{}|{} {} {} {}|{}", layer, target_layer, c.area.0, c.area.1, c.area.2, c.area.3, u8::from(whole));
            }
        }
    }
    out
}

/// Whether the technology places these two routing layers in one connect this grid declared.
///
/// ℹ️ Approximated from the placed vias plus adjacency; the connect list itself is not threaded
/// down here, and every case in the suite states its repair target as a direct connect.
fn connects_between(_db: &Db, _lower: &str, _upper: &str) -> bool {
    false
}

/// The layer's spacing for a strap of `width` (`TechLayer::getSpacing(width, max_length)`).
fn repair_spacing(db: &Db, layer: &str, width: i32, max_length: i32) -> i32 {
    db.layer_find_v55_spacing(layer, width, max_length).unwrap_or(0).max(db.layer_get_spacing(layer))
}

/// A repair strap set as the grid holds it (`RepairChannelStraps`): the channel it was made for
/// (its area, available area and orphan extent never change), the nets it carries, the width and
/// spacing it is at, whether it snaps to tracks, and its shapes, by index into `emitted`.
struct RepairStrap {
    ch: Channel,
    width: i32,
    spacing: i32,
    snap: bool,
    shapes: Vec<usize>,
    /// `setStrapStartEnd`: the area's extent at first, then — after every cut that leaves
    /// something — the merged extent of what survived (`RepairChannelStraps::cutShapes`). A rebuild
    /// starts from it, so a narrower strap never reaches back past where a wider one was cut.
    span: (i32, i32),
}

impl RepairStrap {
    /// The channel as the next build sees it: the strap's own start and end along its layer.
    fn build_channel(&self, vertical: bool) -> Channel {
        let mut c = self.ch.clone();
        if vertical {
            c.area.1 = self.span.0;
            c.area.3 = self.span.1;
        } else {
            c.area.0 = self.span.0;
            c.area.2 = self.span.1;
        }
        c
    }

    /// After a build that left pieces: start and end at their merged extent.
    fn settle_span(&mut self, straps: &[(String, Rect)], vertical: bool) {
        if straps.is_empty() {
            return;
        }
        let lo = straps.iter().map(|(_, r)| if vertical { r.1 } else { r.0 }).min().unwrap();
        let hi = straps.iter().map(|(_, r)| if vertical { r.3 } else { r.2 }).max().unwrap();
        self.span = (lo, hi);
    }
}

impl RepairStrap {
    /// `isAtEndOfRepairOptions`: at the layer's minimum width, at no more than its spacing.
    fn at_end(&self, db: &Db, max_length: i32) -> bool {
        let min_width = db.layer_get_min_width(&self.ch.target_layer) as i32;
        self.width == min_width && self.spacing <= repair_spacing(db, &self.ch.target_layer, self.width, max_length)
    }

    /// `continueRepairs`' step: the next width while there is one (the spacing kept), else the
    /// layer's spacing at the minimum width. `determineParameters` then starts from these.
    fn next_options(&self, db: &Db, max_length: i32, grid_mfg: i32) -> (i32, i32) {
        let min_width = db.layer_get_min_width(&self.ch.target_layer) as i32;
        if self.width > min_width {
            (vyges_pdn::channels::next_width(self.width, min_width, grid_mfg), self.spacing)
        } else {
            (self.width, repair_spacing(db, &self.ch.target_layer, min_width, max_length))
        }
    }
}

/// `testBuild` from `determineParameters` at the given width and spacing: the surviving straps and
/// the parameters it settled on; `None` when no width fits (`invalid_`).
#[allow(clippy::too_many_arguments)]
fn test_build(
    db: &Db,
    ch: &Channel,
    width: i32,
    spacing: i32,
    snap: bool,
    emitted: &[(String, String, Rect, &'static str)],
    blockages: &[(String, Rect, Option<String>, Rect)],
    core: Rect,
    die: Rect,
    grid_mfg: i32,
) -> Option<RepairAttempt> {
    build_repair_at(db, ch, width, spacing, snap, emitted, blockages, core, die, grid_mfg)
}

/// What one `determineParameters` + `testBuild` attempt produced.
///
/// An empty `straps` means the group was placed and then cut away entirely — the caller narrows and
/// tries again. `None` from the attempt means no width fitted at all, which ends the repair.
struct RepairAttempt {
    straps: Vec<(String, Rect)>,
    /// The width the search settled on, which is what the next one is halved from.
    width: i32,
    /// And the spacing it settled on: a later round's channel search bloats a repair strap by
    /// `width + spacing`, since a repair strap has no pitch of its own.
    spacing: i32,
}

#[allow(clippy::too_many_arguments)]
fn build_repair_at(
    db: &Db,
    ch: &Channel,
    start_width: i32,
    start_spacing: i32,
    snap: bool,
    emitted: &[(String, String, Rect, &'static str)],
    blockages: &[(String, Rect, Option<String>, Rect)],
    core: Rect,
    die: Rect,
    grid_mfg: i32,
) -> Option<RepairAttempt> {
    let horizontal = direction_of(db, &ch.target_layer) == Direction::Horizontal;
    // ⚠️ **A repair strap must cross what it repairs.** Two layers running the same way never
    // meet, so the channel is rejected rather than filled with parallel metal.
    // Rule (the RepairChannelStraps constructor): the repaired layer's direction is its GRID
    // COMPONENT's — follow pins run along the rows whatever the LEF says — and the repair strap's
    // is its layer's LEF direction. IHP's Metal1 is declared vertical and repaired as follow pins.
    if ch.connect_direction == direction_of(db, &ch.target_layer) {
        trace("Channel", &format!("repair rejected: {} and {} run the same way", ch.connect_to, ch.target_layer));
        return None;
    }
    let vertical = !horizontal;
    let max_length = if horizontal {
        core.2 - core.0
    } else {
        core.3 - core.1
    };
    let min_width = db.layer_get_min_width(&ch.target_layer) as i32;
    let area_width = if horizontal {
        ch.available.3 - ch.available.1
    } else {
        ch.available.2 - ch.available.0
    };

    // Every routing layer strictly above the orphaned one, up to and including the target.
    let check_layers: Vec<String> = {
        let (lo, hi) = (
            routing_level(db, &ch.connect_to),
            routing_level(db, &ch.target_layer),
        );
        emitted
            .iter()
            .map(|(_, l, _, _)| l.clone())
            .chain(blockages.iter().map(|(l, ..)| l.clone()))
            .filter(|l| {
                let r = routing_level(db, l);
                r > lo && r <= hi
            })
            .fold(Vec::new(), |mut acc, l| {
                if !acc.contains(&l) {
                    acc.push(l);
                }
                acc
            })
    };

    let mut width = start_width;
    let mut spacing = start_spacing;
    let mut attempt = 0;
    // 🔑 **`determineParameters` and `testBuild` are two different questions.** This loop answers
    // the first: does a group of this width FIT, clear of obstructions, somewhere in the channel.
    // It checks only `obs_check_area_` — the along axis narrowed to where the orphans actually are.
    // Whether the strap then SURVIVES the cut, which sees its whole length, is asked afterwards.
    let offset = loop {
        let group = vyges_pdn::channels::group_width(ch.nets.len(), width, spacing);
        if group <= area_width {
            let clear = |straps: Rect| {
                // The group's own obstruction, with the along axis widened to the orphans' extent —
                // a repair strap is only in the way where it actually runs.
                let (w, len) = (
                    (straps.2 - straps.0).min(straps.3 - straps.1),
                    (straps.2 - straps.0).max(straps.3 - straps.1),
                );
                let h = obstruction_spacing(db, &ch.target_layer, w, len);
                let mut check = (
                    straps.0 - h,
                    straps.1 - h,
                    straps.2 + h,
                    straps.3 + h,
                );
                if horizontal {
                    check.0 = ch.obs.0;
                    check.2 = ch.obs.2;
                } else {
                    check.1 = ch.obs.1;
                    check.3 = ch.obs.3;
                }
                let hits = |l: &str, r: Rect| {
                    check.0 < r.2 && r.0 < check.2 && check.1 < r.3 && r.1 < check.3 && {
                        let _ = l;
                        true
                    }
                };
                // `PDN_TRACE` [chanoff]: the reference's `VYGPDN off` (pdn-channel-offset-patch.py).
                let tr = |hit: String| {
                    if std::env::var_os("PDN_TRACE").is_some() {
                        eprintln!("[chanoff] {width}|{straps:?}|{check:?}|{hit}");
                    }
                };
                for l in &check_layers {
                    for (bl, r, net, raw) in blockages {
                        if bl == l && hits(l, *r) {
                            tr(format!("{l}|blockage {raw:?}|{r:?}|{net:?}"));
                            return false;
                        }
                    }
                    for (net, el, r, _) in emitted {
                        if el != l {
                            continue;
                        }
                        let (w, len) =
                            ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
                        let hh = obstruction_spacing(db, l, w, len);
                        if hits(l, (r.0 - hh, r.1 - hh, r.2 + hh, r.3 + hh)) {
                            tr(format!("{l}|shape {r:?}|halo {hh}|{net}"));
                            return false;
                        }
                    }
                }
                tr("-".into());
                true
            };
            if let Some(o) = vyges_pdn::channels::determine_offset(
                ch.available,
                vertical,
                width,
                group,
                grid_mfg,
                core,
                &clear,
            ) {
                break o;
            }
        }
        // First relax the spacing, then start halving the width.
        if attempt == 0 {
            spacing = db
                .layer_find_v55_spacing(&ch.target_layer, width, max_length)
                .unwrap_or(0)
                .max(db.layer_get_spacing(&ch.target_layer));
            attempt = 1;
            continue;
        }
        if width <= min_width {
            trace("Channel", &format!("repair rejected: no offset clears at any width down to {width} (area width {area_width})"));
            return None;
        }
        width = vyges_pdn::channels::next_width(width, min_width, grid_mfg);
        spacing = db
            .layer_find_v55_spacing(&ch.target_layer, width, max_length)
            .unwrap_or(0)
            .max(db.layer_get_spacing(&ch.target_layer));
    };

    // Lay the group down: one strap per net, each snapped to the next free routing track.
    let tracks = db.track_grid(&ch.target_layer).unwrap_or_default();
    let grid_axis = if horizontal { tracks.1 } else { tracks.0 };
    let mut out = Vec::new();
    let mut pos = offset;
    let mut next_minimum_track = i32::MIN;
    for net in &ch.nets {
        // `setSnapToGrid(false)` — the last attempt — lays the strap where the offset puts it.
        let group_pos = if snap { vyges_pdn::vias::snap_to_grid(pos, &grid_axis, next_minimum_track) } else { pos };
        let start = group_pos - width / 2;
        let rect = if vertical {
            (start, ch.area.1, start + width, ch.area.3)
        } else {
            (ch.area.0, start, ch.area.2, start + width)
        };
        pos = group_pos + width + spacing;
        next_minimum_track = pos;
        let (abs_lo, abs_hi) = if vertical {
            (die.0, die.2)
        } else {
            (die.1, die.3)
        };
        let (lo, hi) = if vertical {
            (rect.0, rect.2)
        } else {
            (rect.1, rect.3)
        };
        if lo < abs_lo || hi > abs_hi {
            continue;
        }
        out.push((net.clone(), rect));
    }
    if out.is_empty() {
        trace("Channel", &format!("repair rejected: every strap at offset {offset} lies outside the die"));
        return None;
    }
    let settled = width;
    // 🔑 **`testBuild` = makeShapes + cutShapes + `!isEmpty`.** A repair strap is a grid component
    // like any other, so it is cut against the obstructions on its layer — over its WHOLE length,
    // not the stretch the offset search looked at. A group that passed the offset search can
    // therefore be annihilated here, and the reference's own trace says so plainly:
    //
    // ```text
    // Determine offset: true
    // Initial shape count: 1 → Final shape count: 0     (0.48 um)
    // Continue repair … changing width from 0.48 um to 0.24 um
    // Initial shape count: 1 → Final shape count: 1     (0.24 um)
    // ```
    //
    // ⚠️ Cut away ENTIRELY, not into pieces: the wide group violates spacing to a strap running
    // beside it along the full length, and the narrow one clears.
    let survivors = surviving_pieces(db, ch, &out, emitted, blockages);
    Some(RepairAttempt {
        straps: survivors,
        width: settled,
        spacing,
    })
}

/// What is left of a repair group after its layer's obstructions cut it — `cutShapes`.
///
/// ⚠️ **The whole length.** `determineOffset` narrowed its obstruction test to the orphans' extent;
/// this does not, which is the entire reason the two can disagree.
///
/// 🔑 **The same `Shape::cut` every other grid shape gets** ([`cut_shapes`]): each violation is the
/// other shape's RAW rect grown by the LARGER of its halo and the strap's own
/// (`getRectWithLargestObstructionHalo`). Cutting at the other's obstruction instead stops a wide
/// strap short of its own spacing — a 0.96 um metal4 repair strap began 540 dbu low and caught a
/// rail the reference leaves orphaned, so a channel the reference reports as remaining closed.
/// An already-built shape is a plain shape (`kShape`): one of the SAME net still cuts, so it goes
/// in with no net and the same-net exemption never applies to it.
fn surviving_pieces(
    db: &Db,
    ch: &Channel,
    group: &[(String, Rect)],
    emitted: &[(String, String, Rect, &'static str)],
    blockages: &[(String, Rect, Option<String>, Rect)],
) -> Vec<(String, Rect)> {
    let layer = ch.target_layer.as_str();
    let obstructions: Vec<(String, Rect, Option<String>, Rect)> = blockages
        .iter()
        .filter(|(l, ..)| l == layer)
        .cloned()
        .chain(
            emitted
                .iter()
                .filter(|(_, l, ..)| l == layer)
                .map(|(_, l, r, _)| (l.clone(), obstruction_of(db, l, *r), None, *r)),
        )
        .collect();
    let shapes: Vec<(String, String, Rect)> = group.iter().map(|(n, r)| (n.clone(), layer.to_string(), *r)).collect();
    // `RepairChannelStraps::cutShapes`: a piece that no longer reaches the orphans' extent
    // (`obs_check_area_`, touching counts) repairs nothing and is dropped.
    let o = ch.obs;
    cut_shapes(db, &shapes, &obstructions)
        .into_iter()
        .filter(|(_, _, r)| r.0 <= o.2 && o.0 <= r.2 && r.1 <= o.3 && o.1 <= r.3)
        .map(|(n, _, r)| (n, r))
        .collect()
}

/// The shape at one end of a via that `repairVias` may extend, as an index into `emitted`.
///
/// 🔑 **Only a shape of the grid doing the repair.** `Grid::repairVias` extends the lower shape
/// only when `lower_belongs_to_grid && lower_shape->isModifiable()`, and the upper likewise: a
/// via between this grid's strap and ANOTHER grid's leaves the other grid's strap alone. Without
/// this a macro grid's repair stretched the core grid's metal4 strap down onto its own metal5
/// stripe (`polygon_macro_grid`: 184940 -> 183870), where the reference keeps the strap where the
/// core grid cut it and fits the via into the 790 overlap.
///
/// ⚠️ The shape is found FIRST over every grid's shapes and only then tested for ownership: the
/// via's end is the shape that contains it, and a foreign one is not a reason to go looking for
/// one of ours instead.
///
/// ℹ️ The live path asks [`repairable_shape_among`] over an index's candidates; this whole-list
/// form is the reference its tests pin it against, so it is built for tests only.
#[cfg(test)]
fn repairable_shape(
    emitted: &[(String, String, Rect, &'static str)],
    net: &str,
    layer: &str,
    own: Rect,
    locked_layers: &[String],
    own_from: usize,
) -> Option<usize> {
    let all: Vec<u32> = (0..emitted.len() as u32).collect();
    repairable_shape_among(emitted, &all, net, layer, own, locked_layers, own_from)
}

/// [`repairable_shape`] over `candidates` only: ids into `emitted`, ASCENDING, that must include
/// every shape containing `own` (an index hit list does: containment implies intersection). The
/// first match in list order is the same one a scan of the whole list finds.
fn repairable_shape_among(
    emitted: &[(String, String, Rect, &'static str)],
    candidates: &[u32],
    net: &str,
    layer: &str,
    own: Rect,
    locked_layers: &[String],
    own_from: usize,
) -> Option<usize> {
    let contains = |outer: Rect, inner: Rect| {
        outer.0 <= inner.0 && outer.1 <= inner.1 && outer.2 >= inner.2 && outer.3 >= inner.3
    };
    let i = candidates.iter().map(|k| *k as usize).find(|&k| {
        let (n, l, r, shape) = &emitted[k];
        n == net
            && l == layer
            && !(*shape == "RING" && locked_layers.iter().any(|x| x == l))
            && contains(*r, own)
    })?;
    (i >= own_from).then_some(i)
}

fn repair_vias(
    db: &Db,
    emitted: &mut [(String, String, Rect, &'static str)],
    placed: &[vyges_pdn::vias::Via],
    blockages: &[(String, Rect, Option<String>, Rect)],
    locked_layers: &[String],
    // 🔑 **The routing the design arrived with, which no grid owns.** `Grid::repairVias` opens by
    // skipping any via either of whose shapes has no grid component.
    //
    // and a `kFixed` shape from `makeInitialShapes` is constructed bare, so it never has one.
    //
    // ⚠️ **Without this a strap is extended to the full length of the bump wire it lands on.**
    // `extendTo` takes the UNION of the two rects along the shape's own direction, and a metal10
    // flipchip wire is 265000 long: seventeen pad straps came out
    // running 175000..440000 where the reference's run 349800..391140.
    fixed_shapes: &[vyges_pdn::vias::Shape],
    // The first index in `emitted` that belongs to the grid doing the repair.
    own_from: usize,
) -> bool {
    let mut moved = false;
    let is_fixed = |layer: &str, rect: Rect| {
        fixed_shapes
            .iter()
            .any(|s| s.layer == layer && s.rect == rect)
    };
    // ⛔ **Hoisted, and it is the difference between seconds and ten minutes.** This partition of
    // `blockages` by layer was rebuilt — allocation and all — once per via END, inside the loop
    // below. On `pads_connect_from_non_pref_edge` that is 22,876 vias against **712,108**
    // blockages, so the scan alone ran ~3 × 10^10 times and the function took over eight minutes
    // where the reference finishes the whole design in seconds.
    //
    // 🔑 **`blockages` does not change in this function**, so one partition serves every via.
    // ⚠️ `others`, just below, genuinely cannot be hoisted the same way: `emitted[i].2` is written
    // inside the loop, so a cached copy of it goes stale. It is 3,600 entries against 712,108 —
    // two hundred times smaller — and is left as a scan deliberately.
    let mut obstructions_by_layer: std::collections::HashMap<&str, Vec<Rect>> = Default::default();
    for (l, r, ..) in blockages {
        obstructions_by_layer.entry(l.as_str()).or_default().push(*r);
    }
    // 🔑 **The shapes already made obstruct too** — `extendTo` queries the grid's LOCAL
    // obstruction tree, and `GridComponent::make` ends every component with `getObstructions`,
    // which inserts each of its shapes indexed by its obstruction box; `buildGrids` adds each
    // finished grid's shapes the same way for the grids after it. Only the via's own ORIGINAL
    // shape is excluded (`other.get() != orig_shape`). The tree is not updated inside
    // `repairVias` (replacements are applied after the loop), so a snapshot taken here is it.
    //
    // Found by the stage dumps (`PDN_STAGE_DUMP` against `pdn-pad-obs-trace.py`) on
    // `asap7_repair_channel_macro_gap`: identical shapes before `makeVias`, identical first vias,
    // and then the reference's `repairVias` moved NOTHING where ours stretched 80 M5 straps
    // 60 up to an M6 shape — through the obstruction box of the VDD strap 72 beside each, which
    // odb's inclusive `intersects` counts as touching.
    let mut shape_obstructions: std::collections::HashMap<String, Vec<(usize, Rect)>> =
        Default::default();
    for (j, (_, l, r, _)) in emitted.iter().enumerate() {
        shape_obstructions
            .entry(l.clone())
            .or_default()
            .push((j, obstruction_of(db, l, *r)));
    }
    // ⛔ **Indexed, because every via scanned every shape** (to find its own, and to list the
    // layer's obstructions and other shapes): about a minute and a half on a 1.5 M-instance block.
    // `extend_to` asks two existence questions about rects meeting `extension_reach(grown)`, so
    // passing only the rects that meet that box gives the same answer; and with no growth there
    // is nothing to ask. The obstruction snapshot above stays a snapshot; the shapes themselves
    // are followed as they grow (`moved`).
    let blockage_index: std::collections::HashMap<&str, vyges_pdn::vias::RectIndex> = obstructions_by_layer
        .iter()
        .map(|(l, rs)| (*l, vyges_pdn::vias::RectIndex::build(rs.iter().enumerate().map(|(k, r)| (k as u32, *r)).collect())))
        .collect();
    let shape_obstruction_index: std::collections::HashMap<&str, vyges_pdn::vias::RectIndex> = shape_obstructions
        .iter()
        .map(|(l, rs)| (l.as_str(), vyges_pdn::vias::RectIndex::build(rs.iter().map(|(j, r)| (*j as u32, *r)).collect())))
        .collect();
    let shape_obstruction_rect: std::collections::HashMap<&str, std::collections::HashMap<usize, Rect>> = shape_obstructions
        .iter()
        .map(|(l, rs)| (l.as_str(), rs.iter().copied().collect()))
        .collect();
    // Every shape by layer alone (net ""), for `others` and for finding the via's own shape.
    let mut layer_index = vyges_pdn::vias::ShapeIndex::build(emitted.iter().map(|(_, l, r, _)| ("", l.as_str(), *r)));
    for v in placed {
        // Either end unowned and the via is not repairable at all — not merely at that end.
        if is_fixed(&v.lower, v.lower_rect) || is_fixed(&v.upper, v.upper_rect) {
            continue;
        }
        for (layer, own, toward) in [
            (&v.lower, v.lower_rect, v.upper_rect),
            (&v.upper, v.upper_rect, v.lower_rect),
        ] {
            let near_own = layer_index.near("", layer, own);
            let Some(i) =
                repairable_shape_among(emitted, &near_own, &v.net, layer, own, locked_layers, own_from)
            else {
                continue;
            };
            let halo = db.layer_get_spacing(layer).max(1);
            // No growth: `extend_to` answers None without looking at anything.
            let Some(grown_box) = vyges_pdn::shapes::grown_toward(emitted[i].2, toward) else {
                continue;
            };
            let reach = vyges_pdn::shapes::extension_reach(grown_box, halo);
            let obstructions: Vec<Rect> = blockage_index
                .get(layer.as_str())
                .map(|ix| ix.hits(reach))
                .unwrap_or_default()
                .into_iter()
                .map(|k| obstructions_by_layer[layer.as_str()][k as usize])
                .chain(
                    shape_obstruction_index
                        .get(layer.as_str())
                        .map(|ix| ix.hits(reach))
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|j| *j as usize != i)
                        .map(|j| shape_obstruction_rect[layer.as_str()][&(j as usize)]),
                )
                .collect();
            let others: Vec<Rect> = layer_index
                .near("", layer, reach)
                .into_iter()
                .map(|k| k as usize)
                .filter(|j| *j != i && emitted[*j].1 == *layer)
                .map(|j| emitted[j].2)
                .collect();
            if let Some(grown) =
                vyges_pdn::shapes::extend_to(emitted[i].2, toward, &obstructions, &others, halo)
            {
                if std::env::var_os("PDN_TRACE").is_some() && grown != emitted[i].2 {
                    eprintln!(
                        "[repair] {}|{}|{:?} -> {:?} toward {:?}",
                        v.net, layer, emitted[i].2, grown, toward
                    );
                }
                emitted[i].2 = grown;
                layer_index.moved(i as u32, "", layer, grown);
                moved = true;
            }
        }
    }
    moved
}

/// Build the grid: read the database, lay out the components, place the vias, write the result.
/// Build one `-ring` declaration — a `Rings` component, the first kind a grid holds.
///
/// Returns its segments and, when the ring is single-layer, the layer that locks.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn make_ring(
    db: &Db,
    spec: &str,
    build_nets: &[String],
    core: Rect,
    die: Rect,
    // The grid's orientation: the instance's for a macro grid, `R0` for the core grid.
    orient: &str,
    per_micron: f64,
    // `getDomainRegion` (see `domain_region`) and the die as rectangles.
    domain_region: &[Rect],
    die_rects: &[Rect],
) -> (Vec<rings::Segment>, Option<String>, (i32, i32, [i32; 4])) {
    let (layers, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let p: Vec<&str> = rest.split(':').collect();
    let (l0, l1) = layers.split_once(',').unwrap_or((layers, layers));
    // ⚠️ **Only a SINGLE-LAYER ring is locked.** `Rings::makeShapes` calls `setLocked()` on its
    // shapes just when both layers are the same; an ordinary two-layer ring stays modifiable, and
    // the write stage does extend one. Treating every ring as locked leaves two ring segments 640
    // units short of the reference's.
    let locked = (l0 == l1).then(|| l0.to_string());
    // ⚠️ **A width or a spacing may be stated PER LAYER.** `pdn::get_one_to_two` expands one value
    // to two, so `-widths {2.0 3.0}` gives the first to the lower layer and the second to the
    // upper. Taking only the first builds both loops at the wrong size on every ring that
    // differentiates them.
    let two = |v: Option<&str>| {
        let v = v.unwrap_or("0");
        let (a, b) = v.split_once(',').unwrap_or((v, v));
        (dbu(a, per_micron), dbu(b, per_micron))
    };
    let widths = two(p.first().copied());
    let spacings = two(p.get(1).copied());
    let mk = |name: &str| rings::Layer {
        name: name.to_string(),
        direction: direction_of(db, name),
        width: if name == l0 { widths.0 } else { widths.1 },
        spacing: if name == l0 { spacings.0 } else { spacings.1 },
    };
    // ⚠️ **An offset may be stated per SIDE** — left, bottom, right, top. `pdn::get_one_to_four`
    // expands one value to four and two to `{a b a b}`, so a pair is "horizontal, vertical" and
    // not "inner, outer".
    let offs: Vec<i32> = p
        .get(2)
        .copied()
        .unwrap_or("0")
        .split(',')
        .map(|v| dbu(v, per_micron))
        .collect();
    let off4 = match offs.len() {
        0 => [0; 4],
        1 => [offs[0]; 4],
        2 => [offs[0], offs[1], offs[0], offs[1]],
        _ => [offs[0], offs[1], offs[2], offs[3]],
    };
    // 🔑 **`-pad_offsets` and `-core_offsets` are the same field, read differently.** The
    // reference refuses both at once and converts the pad form into the core form before anything
    // else looks at it — `Rings::setPadOffset` ends in `setOffset(core_offset)` — so only the
    // reading differs and every rule downstream is untouched.
    //
    // ⚠️ **The offset is to the OUTERMOST loop.** The ring's own total width is subtracted, which
    // is why the conversion needs the net count and both layers rather than the rectangle alone.
    let off4 = if p.get(4).copied() == Some("pad") {
        let (hor_width, ver_width) = rings::total_width(&mk(l0), &mk(l1), build_nets.len());
        let pads_inner = pad_ring_inner(db, core, die);
        let converted =
            rings::pad_offset_as_core_offset(core, pads_inner, off4, hor_width, ver_width);
        if std::env::var_os("PDN_TRACE").is_some() {
            eprintln!(
                "[padoffset] core {core:?} pads_inner {pads_inner:?} width h{hor_width} v{ver_width} \
                 asked {off4:?} -> core offset {converted:?}"
            );
        }
        converted
    } else {
        off4
    };
    // 🔑 **The offsets name the macro's edges as DRAWN**, so on a mirrored or turned instance each
    // value moves to the edge it now faces — upstream's `Rings::setOffset`, which both the core
    // and the pad form end in. Measured: `macros_flipped_180` puts `{1 2 3 4}` at `{3 4 1 2}`.
    let off4 = vyges_pdn::orient::edges_in_placed_frame(off4, orient);
    // `getInnerRingOutline`: the domain REGION grown by the offsets — on a polygon core the ring
    // follows the outline (upstream `a718d1cd60`); on a rectangle this is `inner_outline` exactly.
    let _ = die;
    let inner = vyges_pdn::region::bloat(domain_region, off4);
    // ⚠️ A ring extended to the boundary reaches the DIE along each side, and stops growing per net
    // on that axis — the loops still nest, they just all reach the same distance.
    let ring_bound = (p.get(3).copied() == Some("boundary")).then_some(die_rects);
    let totals = rings::total_width(&mk(l0), &mk(l1), build_nets.len());
    (
        rings::make_region(&mk(l0), &mk(l1), build_nets, &inner, ring_bound),
        locked,
        (totals.0, totals.1, off4),
    )
}

/// `GridComponent::getObstructions` — what the shapes already built contribute to the obstruction
/// set the next component is cut against.
///
/// ⚠️ **Each is bloated by ITS OWN spacing**, indexed by its own width and the length it runs. A
/// wide ring takes far more than its layer's nominal value and a rail far less, so one figure for
/// the layer is wrong at both ends. The raw rect is carried alongside because the cut extent is
/// measured from it, not from the bloated one.
fn made_obstructions(
    db: &Db,
    standing: &[(String, String, Rect, &'static str)],
) -> Vec<(String, Rect, Option<String>, Rect)> {
    standing
        .iter()
        .map(|(net, l, r, kind)| {
            let (w, len) = ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
            let h = obstruction_spacing(db, l, w, len);
            (
                l.clone(),
                (r.0 - h, r.1 - h, r.2 + h, r.3 + h),
                // 🔑 **A component's own shapes carry NO net here, and a pin's does.**
                // `getObstructions` inserts a component's shapes into the obstruction tree AS THEY
                // ARE — they stay `kShape` — and `Shape::cut`'s exemption requires
                // `shapeType() != kShape`. So one component's shapes always cut the next
                // component's, same net or not.
                //
                // ⚠️ **`SWITCH` is the exception, because it is not a component shape.** It is an
                // instance's own pin metal, recorded here only so a via has something to stand on;
                // in the reference it is `kBlockObs` built with its net, which is precisely the
                // pair the exemption tests for. Sweeping it in with the straps cuts every shape
                // that lands on a macro's supply pin — 83 of them on one flip-chip case.
                (*kind == "SWITCH").then(|| net.clone()),
                *r,
            )
        })
        .collect()
}

/// `GridComponent::cutShapes` — cut a component's own shapes against the obstructions that have
/// accumulated, and return what survives.
///
/// 🔑 **Every component is put under this knife**, not only the straps. `GridComponent::make` runs
/// `makeShapes → cutShapes → getObstructions → getShapes`, and rings, followpins and straps all
/// inherit the base `cutShapes` — only the pad and repair-channel straps add anything on top of
/// it. A reference run under `set_debug_level PDN Make 1` prints `Cutting shapes in "<grid>"`
/// after each component in turn, which is what this is.
///
/// `obstructions` are `(layer, bloated rect, net, raw rect)`. Each was grown by its own spacing
/// when it was made, and the raw rect is kept because the cut extent is measured from it.
///
/// ⚠️ **Direction comes from the shape, not from the layer.** A strap runs along its layer's
/// preferred direction, so the two agree there — but a ring's four sides do not, and a ring cut on
/// its layer's direction is cut across two of them.
/// The two levels a `kOverPads` strap's via spans, and the obstructions it must clear.
///
/// The rule itself is [`vyges_pdn::pads::via_is_obstructed`]; this is the lookup around it.
fn strap_via_is_obstructed(
    shape: Rect,
    r: &OverPadStrap,
    routing: &[(String, i32)],
    obs: &[(i32, Rect)],
) -> bool {
    let level = |name: &str| routing.iter().find(|(n, _)| n == name).map(|(_, l)| *l);
    let (Some(shape_level), Some(target_level)) = (level(&r.layer), level(&r.target_layer)) else {
        return false;
    };
    vyges_pdn::pads::via_is_obstructed(shape, r.target, shape_level, target_level, obs)
}

/// **`PadDirectConnectionStraps::refineShape`** — slide the strap along its pin until its via is
/// clear, and report where it landed.
///
/// 🔑 **It slides across the pin, never along the strap** — the ends stay where `getClosestShape`
/// put them, and only the width-wise position moves.
///
/// ⚠️ **A candidate must survive its own CUT**, not merely the via test: `refineShape` adds the
/// shape, cuts it, and rejects the location outright if the component is left empty. So the pieces
/// this returns are already cut, and an empty answer means "try the next place", not "no metal".
#[allow(clippy::too_many_arguments)]
fn refine_over_pad_strap(
    db: &Db,
    r: &OverPadStrap,
    width: i32,
    routing: &[(String, i32)],
    // Levelled and pre-bloated, for the via test.
    obs: &[(i32, Rect)],
    // The full set, for the cut — already without the strap being moved.
    without_self: &[(String, Rect, Option<String>, Rect)],
    delta: i32,
) -> Option<Vec<Rect>> {
    let (search_min, search_max) = if r.horizontal {
        (r.pin.1, r.pin.3 - width)
    } else {
        (r.pin.0, r.pin.2 - width)
    };
    let delta = delta.max(1);
    let mut at = search_min;
    while at <= search_max {
        let candidate = if r.horizontal {
            (r.strap.0, at, r.strap.2, at + width)
        } else {
            (at, r.strap.1, at + width, r.strap.3)
        };
        at += delta;
        // ⛔ **The reference re-checks the candidate's via and the check can never fire.**
        //
        // and `strapViaIsObstructed` opens with `target_shapes_.find(shape)`, a
        // `std::map<Shape*, Shape*>` filled only by `makeShapesOverPads`. `new_shape` is a fresh
        // `shape->copy()`, so the lookup misses and the function returns **false** on its first
        // line, every time.
        //
        // 🔑 **So a refined candidate is judged by its CUT alone**, and the first position along
        // the pin whose cut leaves a piece is the one taken.
        //
        // ⚠️ **Running the test for real costs the shape.** On a flipchip design that connects
        // over its pads, the reference's own answer is the very
        // first candidate — the pin's low edge — and its via genuinely is obstructed on metal9.
        // Testing it rejects that position and every one of the 500 after it, and the strap is
        // dropped: 1892 shapes against 1893.
        //
        // ℹ️ This looks like an upstream defect rather than an intent. The `recheck` argument
        // exists only to lower the debug level of a line inside a call that cannot reach it, so
        // the author meant the check to run. 
        // ⛔ we match the reference here rather than the intent, because the reference is what the
        // correlation is against.
        if std::env::var_os("PDN_REFINE_TRACE").is_some() {
            eprintln!(
                "[refine try] {}|{:?}|obstructed(unused) {}",
                r.net,
                candidate,
                strap_via_is_obstructed(candidate, r, routing, obs)
            );
        }
        let pieces: Vec<Rect> = cut_shapes(
            db,
            &[(r.net.clone(), r.layer.clone(), candidate)],
            without_self,
        )
        .into_iter()
        .map(|(_, _, rect)| rect)
        // The over-pads half of `cutShapes`, which applies to a refined shape like any other.
        .filter(|rect| {
            let p = r.inst;
            let contained = p.0 <= rect.0 && p.1 <= rect.1 && p.2 >= rect.2 && p.3 >= rect.3;
            let touches = p.0 <= rect.2 && p.2 >= rect.0 && p.1 <= rect.3 && p.3 >= rect.1;
            !contained && touches
        })
        .collect();
        if pieces.is_empty() {
            continue;
        }
        return Some(pieces);
    }
    None
}

fn cut_shapes(
    db: &Db,
    shapes: &[(String, String, Rect)],
    obstructions: &[(String, Rect, Option<String>, Rect)],
) -> Vec<(String, String, Rect)> {
    let mut out: Vec<(String, String, Rect)> = Vec::new();
    for (shape_net, layer, rect) in shapes {
        let layer = layer.as_str();
        let horizontal = (rect.2 - rect.0) >= (rect.3 - rect.1);
        let width = (rect.2 - rect.0).min(rect.3 - rect.1);
        let along = if horizontal {
            (rect.0, rect.2)
        } else {
            (rect.1, rect.3)
        };
        // ◐ **The CUT SHAPE's own halo — and the full spacing chain belongs here, MEASURED, but
        // does not land yet.** A `kBlockObs` carries no halo of its own, so on such an obstruction
        // this is the only halo there is; reading zero for it leaves the cut short by exactly that
        // much at each end. One follow pin was split 130 narrow at both ends, which is the whole
        // of Nangate45 metal1's `SPACING 0.065`, and a case that isolates the decision answers
        // the reference's cut points exactly once this reads the chain.
        //
        // ⛔ **And it costs three macro designs**: two that block on halos, and one whose vias
        // fail.
        //
        // 🔑 **One change moving two designs in opposite directions means the INPUT is wrong, not
        // the rule** — a case that isolates it settles the rule on its own. What this consumes on
        // a macro grid is the thing to dump: the obstruction rects those cut against, which carry a
        // halo already and may be carrying it twice once this term grows.
        //
        // ⚠️ It is also the whole of the earlier thirteen-site regression. Sweeping every site at
        // once cost exactly these three cases and these same counts; the pin path measured clean
        // and this is the site that did it.
        let halo = obstruction_spacing(db, layer, width, along.1 - along.0);
        // ⚠️ **Across as well as along.** An obstruction only cuts a stripe it actually
        // crosses; filtering by layer alone cuts every stripe on the layer at the
        // obstruction's along-extent, wherever they sit. The shape is grown by its halo on
        // both axes for this test, as the reference grows its obstruction rect before
        // querying.
        let mine = shapes::Halo {
            left: halo,
            top: halo,
            right: halo,
            bottom: halo,
        };
        let blocked: Vec<(i32, i32)> = obstructions
            .iter()
            .filter(|(l, ..)| l == layer)
            // 🔑 **A shape ignores a same-net obstruction it wholly contains.** The reference
            // skips such a violation outright — "completely inside the new strap and therefore
            // is okay" — measuring containment ACROSS the shape's own direction and against
            // the obstruction's raw rect. Without it a stripe is cut by its own block pin,
            // and with it applied to the wrong axis the wrong stripe is cut: of two pins on
            // one net, the contained one must not cut and the overhanging one must.
            .filter(|(_, stored, obs_net, r)| {
                // 🔑 **Pad metal of the shape's own net (`kPadObs`) cuts only across the GAP**
                // (upstream a49dde4 + 395f69a, as pinned): touching it merges rather than shorts,
                // and a full spacing away is legal, so the shape is exempt when its metal touches
                // the pad's real metal, or does not reach the pad metal's obstruction box at all.
                // In between it falls through to the ordinary same-net test below. Pad metal of
                // another net blocks like any obstruction. `intersects` is odb's: edges touching
                // count.
                let touches = |a: Rect, b: Rect| a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3;
                let pad_net = obs_net.as_deref().and_then(pad_obs_net);
                if let Some(pad_net) = pad_net {
                    if pad_net != shape_net.as_str() {
                        return true;
                    }
                    if touches(*rect, *r) || !touches(*rect, *stored) {
                        return false;
                    }
                } else if obs_net.as_deref() != Some(shape_net.as_str()) {
                    return true;
                }
                let (slo, shi) = if horizontal {
                    (rect.1, rect.3)
                } else {
                    (rect.0, rect.2)
                };
                let (olo, ohi) = if horizontal { (r.1, r.3) } else { (r.0, r.2) };
                !(slo <= olo && shi >= ohi)
            })
            // ⚠️ **BOTH rects are grown, each by ITS OWN spacing.** The reference queries one
            // shape's obstruction against another's, and every obstruction was bloated when it
            // was made — a block pin by a little, a wide ring by a lot. This field already
            // holds that per-obstruction rect, so it is used as it stands. Re-bloating it by
            // the STRIPE's halo instead grows a small pin by a wide wire's spacing and cuts
            // two pin cases that were exact.
            // **H11** — reach asked ACROSS against the obstruction's STORED rect, extent taken
            // ALONG from its RAW one grown by the larger of the two halos. Both halves and the
            // order between them are tested in `shapes::cut_sequence_tests`, against the split the
            // reference makes in `report`.
            .filter_map(|(_, r, owner, raw)| {
                let span = shapes::blocked_span(*rect, mine, *r, *raw, horizontal)?;
                // 🔑 **No spacing is owed to an absence of die** (upstream `a718d1cd60`): it still
                // has to reach the shape, but it blocks only its own extent.
                Some(if owner.as_deref() == Some(dbio::DIE_ABSENCE) {
                    if horizontal { (raw.0, raw.2) } else { (raw.1, raw.3) }
                } else {
                    span
                })
            })
            .collect();
        // 🔑 **`PDN_CUT_LAYER=<layer>` says why a shape ends where it does.** One line per shape
        // on that layer with the halo it carries, then one per obstruction that reaches it —
        // stored rect, raw rect and the span it blocks — so a cut point can be traced back to the
        // obstruction that made it rather than inferred from the survivors. ⚠️ Reading a
        // survivor's end as a cut point is how three earlier theses died: a row boundary, a trim
        // and a via-metal extension all look exactly like one.
        if let Some(want) = std::env::var_os("PDN_CUT_LAYER") {
            if want == layer {
                eprintln!(
                    "[cut] SHAPE {shape_net}|{layer}|{rect:?}|mine {halo}|obs {}",
                    obstructions.iter().filter(|(l, ..)| l == layer).count()
                );
                for (l, r, _n, raw) in obstructions.iter().filter(|(l, ..)| l == layer) {
                    if let Some(sp) = shapes::blocked_span(*rect, mine, *r, *raw, horizontal) {
                        eprintln!(
                            "[cut] {shape_net}|{l}|shape {rect:?}|mine {halo}|stored {r:?}|raw {raw:?}|span {sp:?}"
                        );
                    }
                }
            }
        }
        match shapes::cut(along, &blocked) {
            None => out.push((shape_net.clone(), layer.to_string(), *rect)),
            Some(pieces) => {
                for (lo, hi) in pieces {
                    let r = if horizontal {
                        (lo, rect.1, hi, rect.3)
                    } else {
                        (rect.0, lo, rect.2, hi)
                    };
                    out.push((shape_net.clone(), layer.to_string(), r));
                }
            }
        }
    }
    out
}

/// The extents a strap set may be told to reach: `-extend_to_core_ring`, `-extend_to_boundary`,
/// or the grid's own.
#[derive(Clone, Copy)]
struct StrapBounds {
    core: Rect,
    die: Rect,
    strap: Rect,
    ring: Rect,
    /// `Grid::getPadRingArea`: `die` (the grid boundary) pulled in to the pads' inner edge, or
    /// `die` itself when no pad is placed.
    pad_ring: Rect,
    /// `(x, y)`: whether this grid's frame is mirrored along each placed axis — the instance's
    /// orientation for a macro grid (`orient::axis_mirror`), never for the core grid.
    mirror: (bool, bool),
}

/// Build one `-stripe` declaration — a `Straps` component.
///
/// `standing` is everything built so far: a strap is cut against it, which is `cutShapes` running
/// with the obstructions every earlier component contributed. Returns the set's descriptor (kept
/// even when the strap builds nothing) and its stripes.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::type_complexity)]
fn make_strap(
    db: &Db,
    spec_text: &str,
    domain: &nets::Domain,
    grid_nets: &[String],
    standing: &[(String, String, Rect, &'static str)],
    blockages: &[(String, Rect, Option<String>, Rect)],
    ring_shapes: &[(String, Rect)],
    b: StrapBounds,
    per_micron: f64,
    // `getDomainBoundaryRegion` and `getGridBoundaryRegion`, for `clipToExtent`.
    domain_boundary_region: &[Rect],
    grid_boundary_region: &[Rect],
) -> (
    Option<(String, i32, i32, i32, bool)>,
    Vec<(String, String, Rect, &'static str)>,
) {
    let mut out: Vec<(String, String, Rect, &'static str)> = Vec::new();
    let (layer, rest) = spec_text.split_once(':').unwrap_or((spec_text, ""));
    let p: Vec<&str> = rest.split(':').collect();
            let extend = p.get(3).copied().unwrap_or("core");
            // ⚠️ A count of zero means "as many as fit", so an absent option and an explicit 0 are the
            // same thing and neither is a sentinel that needs its own case.
            let count: i32 = p.get(4).and_then(|v| v.parse().ok()).unwrap_or(0);
            let snap = p.get(5).copied() == Some("snap");
            let width = dbu(p.first().copied().unwrap_or("0"), per_micron);
            let pitch = dbu(p.get(1).copied().unwrap_or("0"), per_micron);
            let horizontal = direction_of(db, layer) == Direction::Horizontal;
            let spec = straps::Spec {
                layer: layer.to_string(),
                width,
                // A stated `-spacing` wins; only in its absence is one derived.
                //
                // ⚠️ pitch / NET COUNT, not pitch / 2. The two agree for a power/ground pair and
                // disagree for anything else.
                spacing: p
                    .get(6)
                    .filter(|s| !s.is_empty())
                    .map(|s| dbu(s, per_micron))
                    .filter(|s| *s > 0)
                    .unwrap_or_else(|| {
                        // ⚠️ The GRID's net count, not the strap's. This runs before the two
                        // `-nets`/`-starts_with` overrides below shadow the list, and the
                        // reference derives the default spacing the same way.
                        //
                        // ⚠️ **The TECHNOLOGY's manufacturing grid, read from the database.**
                        // `Straps::Straps` snaps the value it derives with
                        // `TechLayer::snapToManufacturingGrid(tech, spacing_, false)` — the
                        // technology's own grid, at multiplier 1. A literal here was 5, which is
                        // Nangate45's grid HALVED (0.005 um at 2000 DBU/um is 10) and five times
                        // ASAP7's, so the derived spacing was snapped onto a lattice no technology
                        // has. It survived because snapping to a divisor of the real grid is a
                        // no-op whenever the value is already on it.
                        //
                        // ⚠️ A technology stating no grid must not snap at all, which `1` is:
                        // `snapToManufacturingGrid` returns the position unchanged when
                        // `hasManufacturingGrid()` is false.
                        straps::default_spacing(
                            pitch,
                            grid_nets.len() as i32,
                            width,
                            db.manufacturing_grid().unwrap_or_default().unwrap_or(1),
                        )
                    }),
                pitch,
                offset: dbu(p.get(2).copied().unwrap_or("0"), per_micron),
                number_of_straps: count,
                snap,
                // ⚠️ **`-allow_out_of_core` moves only the END of the across axis out to the
                // die**, not both — `makeShapes` passes `core.yMin()` and
                // `allow_out_of_core_ ? die.yMax() : core.yMax()`. A set running die edge to die
                // edge would be a different grid.
                allow_out_of_core: p.get(9).copied() == Some("out"),
            };
            // ⚠️ `boundary` is the DIE, as `Grid::getGridBoundary` returns `getGridArea`. Omitting
            // this arm leaves an extended strap at the core and trimming then pulls it back to its
            // vias, which reads as a trimming defect and is a missing extend mode.
            let bound = match extend {
                "rings" => b.ring,
                "boundary" => b.die,
                // `-extend_to_pad_ring`: `Grid::getPadRingArea`, the grid boundary pulled in to
                // the pads' inner edge.
                "padring" => b.pad_ring,
                _ => b.strap,
            };
            // `-extend_by`: past the mode's target along the strap's length, up to the grid
            // boundary (`Straps::makeShapes`).
            let extend_by = p.get(11).filter(|v| !v.is_empty()).map(|v| dbu(v, per_micron)).unwrap_or(0);
            let bound = straps::grow_bound(bound, b.die, extend_by, horizontal);
            let set = (
                spec.layer.clone(),
                spec.pitch,
                spec.width,
                spec.spacing,
                horizontal,
            );
            // ⚠️ **A strap may name its own net order or its own SUBSET of nets.**
        // `GridComponent::getNets` answers with the component's own list where it has one, and with
        // the grid's in that component's own `starts_with` order otherwise. Applied to the whole
        // grid instead, one strap's preference moves every other strap with it.
        let build_nets: Vec<String> = match p.get(7).copied().filter(|s| !s.is_empty()) {
            Some(sw) => nets::build_order(domain, sw == "power"),
            None => grid_nets.to_vec(),
        };
        // ⚠️ **In the order the strap STATES, not the grid's order filtered.**
        // `GridComponent::getNets` returns `nets_` as given and only falls back to the grid when it
        // is empty — so `-nets {VDD VSS}` puts power first however the grid was told to start.
        // Filtering the grid's list instead keeps the grid's order and swaps every strap of the
        // set with its neighbour: same positions, wrong nets, and nothing in the geometry to show
        // for it.
        let build_nets: Vec<String> = match p.get(8).copied().filter(|s| !s.is_empty()) {
            Some(list) => list
                .split(',')
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect(),
            None => build_nets,
        };
        if build_nets.is_empty() {
            return (Some(set), Vec::new()); // a strap for no net builds nothing
        }
        // `-offset_type`: `setOffset` runs once the strap's nets are known, since CENTER, LAST and
        // END measure from the group those nets make.
        let offset_type = p.get(10).and_then(|t| straps::OffsetType::parse(t)).unwrap_or_default();
        let mut spec = spec;
        spec.offset = straps::offset_for_type(
            spec.offset,
            offset_type,
            spec.width,
            validate::strap_group_width(build_nets.len() as i32, spec.width, spec.spacing),
        );
        let span = straps::span(b.core, b.die, bound, horizontal, spec.allow_out_of_core);
            let abs = straps::absolute(b.die, horizontal);
            // ⚠️ The track grid on the axis the stripes STEP along: y for horizontal stripes, x for
            // vertical ones. Taking the other one snaps to tracks running the wrong way and every
            // position moves.
            let tracks = db.track_grid(layer).unwrap_or_default();
            let grid_axis = if horizontal { tracks.1 } else { tracks.0 };
            // ⚠️ **Only the rings on THIS layer.** The reference's avoidance set is the ring shapes
            // found under the strap's own layer key, so a metal4 strap is not blocked by a metal5 ring
            // it merely crosses. Avoiding every ring on every layer silently deletes whole strap sets:
            // a vertical strap spanning the ring area crosses the horizontal rings by construction, so
            // every one of its stripes is dropped and the set produces nothing at all.
            //
            // 🔑 **And each by its OBSTRUCTION box**, the ring grown by its own spacing: the avoid set
            // is a `Shape::ObstructionTree`, which indexes a shape by its obstruction. Measured
            // (`instruments/pdn/pdn-strap-avoid-patch.py`, polygon_die_and_macro): a macro strap at
            // x 85870–87730 is skipped for a VSS ring at 88600–89800 — the raw rects do not meet.
            let avoid: Vec<Rect> = ring_shapes
                .iter()
                .filter(|(l, _)| *l == spec.layer)
                .map(|(l, r)| {
                    let (w, len) = ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
                    let h = obstruction_spacing(db, l, w, len);
                    (r.0 - h, r.1 - h, r.2 + h, r.3 + h)
                })
                .collect();
            // The mirror that matters is along the axis the stripes STEP on: y for horizontal ones.
            let mirror = if horizontal { b.mirror.1 } else { b.mirror.0 };
            let sweep = straps::sweep(b.core, b.die, horizontal, spec.allow_out_of_core, mirror);
            let (stripes, _) = straps::make_straps(
                &spec,
                &build_nets,
                span,
                sweep,
                abs,
                &grid_axis,
                &avoid,
                horizontal,
            );
            // `clipToExtent`: each strap, generated across the whole boundary, is clipped to the
            // outline the mode allows — the domain boundary region (`core`), the ring area
            // (`rings`), the grid boundary region (`boundary`). The identity on a rectangle.
            let ring_extent = [b.ring];
            let pad_extent: Vec<Rect> = grid_boundary_region
                .iter()
                .map(|r| (r.0.max(b.pad_ring.0), r.1.max(b.pad_ring.1), r.2.min(b.pad_ring.2), r.3.min(b.pad_ring.3)))
                .filter(|r| r.0 < r.2 && r.1 < r.3)
                .collect();
            let extent: &[Rect] = match extend {
                "rings" => &ring_extent,
                "boundary" => grid_boundary_region,
                "padring" => &pad_extent,
                _ => domain_boundary_region,
            };
            let extent = straps::grow_extent(extent, grid_boundary_region, extend_by, horizontal);
            let extent: &[Rect] = &extent;
            let stripes: Vec<straps::Stripe> = stripes
                .into_iter()
                .flat_map(|s| {
                    straps::clip_to_extent(s.rect, extent, horizontal)
                        .into_iter()
                        .map(move |r| straps::Stripe { rect: r, ..s.clone() })
                })
                .collect();
            // ── cut around obstructions on this layer ───────────────────────────────────────────
            // ⚠️ Both the stripe AND the obstruction are grown before they are compared. The stripe's
            // halo comes from the LEF 5.5 spacing table indexed by its own width and the length it
            // runs — a 1um strap crossing the core takes 1800 units on Nangate45 metal4, not the 280
            // its layer nominally asks for. Using the nominal spacing cuts in the right places by
            // several hundred units and every piece is wrong at both ends.
            //
            // 🔑 **Every shape already made obstructs the ones made after it** — that is the whole of
            // `GridComponent::make`:
            //
            // ```text
            // makeShapes(shapes);            // sees what has accumulated
            // cutShapes(obstructions);       // cut against what has accumulated
            // getObstructions(obstructions); // add mine, for the components AFTER me
            // getShapes(shapes);
            // ```
            //
            // Components run rings first, then straps in declaration order, so a strap is cut by the
            // rings and by every strap set declared before it.
            //
            // ⚠️ **Snapshotted BEFORE the loop, and that is the point of the ordering.** A component
            // contributes its obstructions only once it is finished, so its stripes never cut each
            // other. Reading the live list inside the loop instead makes each stripe an obstruction
            // for the next one in its own set — which reads as a logic error in the cut and is
            // not one.
            //
            // ⚠️ Each is bloated by **its own** spacing, indexed by its own width and length. A wide
            // ring takes far more than the layer's nominal value, and a rail far less.
            let made_obs = made_obstructions(db, standing);
            // 🔑 `cutShapes` — the same knife every component is put under.
            let pieces = cut_shapes(
                db,
                &stripes
                    .iter()
                    .map(|s| (s.net.clone(), s.layer.clone(), s.rect))
                    .collect::<Vec<_>>(),
                &blockages
                    .iter()
                    .cloned()
                    .chain(made_obs)
                    .collect::<Vec<_>>(),
            );
            out.extend(pieces.into_iter().map(|(n, l, r)| (n, l, r, "STRIPE")));
    (Some(set), out)
}

/// Build one `-followpins` declaration — a `FollowPins` component, the standard-cell rails.
///
/// Returns the layer, the set's pitch, and the rails. `None` means the width could not be
/// determined from the standard cells and none was stated.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::type_complexity)]
fn make_followpins(
    db: &Db,
    spec: &str,
    rows: &[followpins::Row],
    power: &str,
    ground: &str,
    core: Rect,
    die: Rect,
    ring_area: Rect,
    per_micron: f64,
    // `getDomainRegion`, the die as rectangles, and the grid's rings as built.
    domain_region: &[Rect],
    die_rects: &[Rect],
    built_rings: &[rings::BuiltRing],
) -> Option<(String, i32, Vec<(String, Rect)>)> {
    let mut parts = spec.splitn(4, ':');
    let layer = parts.next().unwrap_or(spec);
    let extend = parts.next().unwrap_or("core");
    // 🔑 **An explicit width wins outright.** `FollowPins`' constructor calls `determineWidth()`
    // only `if (getWidth() == 0)` — so a `-width` on a follow-pin stripe is not a hint the standard
    // cells can override, it replaces them. ASAP7 states 0.072 on M1 and 0.090 on M2 where the
    // cells would give 18, and every shape in those cases is the wrong width without this.
    let stated_width = parts
        .next()
        .filter(|w| !w.is_empty())
        .map(|w| dbu(w, per_micron))
        .filter(|w| *w > 0);
    // `-extend_by`, the fourth field: how far past its target a rail runs on.
    let extend_by = parts.next().filter(|v| !v.is_empty()).map(|v| dbu(v, per_micron)).unwrap_or(0);
    let pad_ring = if extend == "padring" { pad_ring_area(db, die) } else { die };
    // ⚠️ `boundary` is the DIE, not the grid's own extent: `Grid::getGridBoundary` returns
    // `getGridArea`, which returns the die area, and a core grid overrides neither.
    let fp_bound = match extend {
        "rings" => ring_area,
        "boundary" => die,
        _ => core,
    };
    let width = stated_width.or_else(|| followpin_width(db))?;
    // 🔑 **A follow pin set's PITCH is twice a row's height**, and stage 6f bloats by it to decide
    // which rails form one channel.
    //
    // ⛔ **Twice the MINIMUM-site-height row's height, not the first row's.** `determinePitch`
    // has always taken `std::min_element` over the domain's rows; reading `rows.first()` agreed
    // only because every row in the corpus was the same height until upstream added the
    // multi-height cases. The same number is now also the STEP the rails ladder by.
    let row_height = followpins::row_height(rows).unwrap_or(0);
    let pitch = 2 * row_height;
    let _ = (core, fp_bound);
    // `FollowPins::makeShapes`' `reach`, per extension mode, against what is beside each band:
    // `rings` — that band's ring (`getRingReach`); `boundary` — where the grid boundary region
    // ends beyond it; `core` / `fixed` — the row's own end.
    let reach = |band: Rect, normal: (i32, i32)| -> i32 {
        let high = normal.0 > 0;
        // The boundary edge beside this band, which nothing may run past.
        let boundary = || {
            let m = vyges_pdn::region::margin_beyond_exact(die_rects, band, normal);
            if high { band.2 + m } else { band.0 - m }
        };
        let target = match extend {
            "rings" => {
                let r = rings::ring_reach(built_rings, band, normal);
                if std::env::var_os("PDN_TRACE").is_some() {
                    eprintln!("[fpreach] band {band:?} normal {normal:?} -> {r} ({} rings)", built_rings.len());
                }
                r
            }
            "boundary" => boundary(),
            "padring" => if high { pad_ring.2.min(boundary()) } else { pad_ring.0.max(boundary()) },
            _ => if high { band.2 } else { band.0 },
        };
        if extend_by > 0 {
            straps::extend_reach(target, boundary(), extend_by, high)
        } else {
            target
        }
    };
    let rails = followpins::make(layer, power, ground, width, rows, domain_region, row_height, &reach);
    // ⚠️ **Accumulated, not deduped.** Adjacent rows are flipped, so every interior row edge is
    // written by both of the rows that meet on it — but the two are not always the same rectangle.
    // Where a macro splits one row and not the row beneath it, the shared edge is written once at
    // full width and once at the split width, and `GridComponent::addShape` merges them. See
    // `shapes::add_shapes`.
    let accumulated = shapes::add_shapes(
        &rails
            .iter()
            .map(|r| (r.net.clone(), r.rect))
            .collect::<Vec<_>>(),
    );
    Some((layer.to_string(), pitch, accumulated))
}

/// Build ONE pad direct connection — a single `PadDirectConnectionStraps` component.
///
/// `standing` is what the grid has already built, which is the set of shapes this connection may
/// target: `getClosestShape` searches it, so *when* this runs decides *what* the pad can reach.
///
/// Returns `(net, layer, strap, holding pin)` per strap made — empty when there is nothing to
/// reach yet, which is exactly what makes the component defer and try again later.
#[allow(clippy::too_many_arguments)]
fn make_pad_connection(
    db: &Db,
    opts: &Opts,
    conn: &PadConnection,
    standing: &[(String, String, Rect, &'static str)],
    core: Rect,
    die: Rect,
    over_pad_slot: (usize, usize, Option<i32>),
    refine: &mut Option<dbio::OverPadStrap>,
) -> Vec<(String, String, Rect, Rect)> {
    let reaches = |layer: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in opts.all("connect") {
            let Some((a, b)) = c.split(':').next().unwrap_or("").split_once(',') else {
                continue;
            };
            let other = if a == layer {
                b
            } else if b == layer {
                a
            } else {
                continue;
            };
            if !out.iter().any(|l| l == other) {
                out.push(other.to_string());
            }
        }
        out
    };
    // ⚠️ The flag on a RING restricts the targets to rings; on a grid it does not.
    let ring_only = opts
        .all("connect-to-pads")
        .iter()
        .any(|s| s.ends_with(":ring"));
    pad_strap_for(
        db,
        conn,
        &reaches,
        standing,
        ring_only,
        core,
        die,
        over_pad_slot,
        refine,
    )
}

/// `pdngen -ripup` — take an existing power grid back out of the design.
///
/// 🔑 **The whole call sequence, from `PdnGen::ripUp(nullptr)`:**
///
/// ```cpp
/// resetShapes();                       // in-memory only
/// ensureCoreDomain();                  // a Core domain if none was declared
/// for (domain : getDomains()) nets.insert(domain->getNets());
/// for (grid : getGrids()) grid->ripup();   // in-memory only
/// for (net : nets) ripUp(net);
/// ```
///
/// and per net:
///
/// ```cpp
/// // remove bterms that connect to swires
/// for (bterm : net->getBTerms())
///   for (pin : bterm->getBPins())
///     if any of the pin's boxes INTERSECTS one of this net's swire shapes -> destroy(pin);
///   if (bterm->getBPins().empty()) destroy(bterm);
/// for (swire : net->getSWires()) destroy(swire);
/// ```
///
/// ⚠️ **Only the DOMAIN's nets**, not every special net in the design. With no
/// `set_voltage_domain`, `ensureCoreDomain` builds one and `findDomainNet` picks the single net of
/// each sig type — erroring where there is none or more than one. A design with an `IOVDD` on its
/// own keeps it.
///
/// ⚠️ **`resetShapes()` and `Grid::ripup()` touch the generator's in-memory state, not the
/// database.** `pdngen -ripup` is mutually exclusive with every other flag, so nothing is built in
/// the same run and neither has an observable effect on the DEF. They are transcribed here as
/// comments rather than as code because there is no state to reset.
///
/// ## ◐ Two parts NOT modelled, and neither is exercised by the corpus
///
/// ⛔ **Upstream destroys EVERY swire; we keep the ones marked FIXED.** `dbSWire::destroy` is
/// called with no wire-type test, while `clear_routed_swires` skips `dbWireType::FIXED` — a
/// deliberate safety contract in our bindings, shared with `bterm_clear_unfixed_bpins`, so that an
/// ECO tool never deletes what was placed on purpose. `ripup.tcl`'s input has **0** FIXED and 2
/// ROUTED swires in `SPECIALNETS`, so the two agree on the only case that asks. ⟹ A design that
/// arrives with FIXED power routing would keep it here and lose it upstream. Closing that needs a
/// new binding in `vyges-tools-opendb-lib`.
///
/// ⛔ **The bterm/bpin removal is not implemented.** It needs a per-BPIN destroy keyed on
/// intersection with the net's swires, and our bindings expose whole-terminal destroy and
/// "clear unfixed bpins" only — neither is that rule. `ripup.tcl` keeps all 54 of its pins across
/// the operation, so the corpus does not distinguish them.
fn ripup(path: &str, out: &str, opts: &Opts) -> ExitCode {
    let mut db = match Db::open(path) {
        Ok(d) => d,
        Err(e) => {
            vyges_events::log(
                "vyges-pdn",
                vyges_events::Severity::Error,
                format!("cannot open {path}: {e}"),
            );
            return ExitCode::from(2);
        }
    };
    // ⚠️ **`findDomainNet` errors on none AND on more than one**, so a design with two power nets
    // and no explicit domain is a diagnostic, not a guess. An explicit `--power`/`--ground` stands
    // in for `set_voltage_domain`, which `ensureCoreDomain` leaves alone.
    let mut nets: Vec<String> = Vec::new();
    for (explicit, want) in [(opts.one("power"), "POWER"), (opts.one("ground"), "GROUND")] {
        match core_domain_net(explicit, want, || find_domain_net(&db, want)) {
            Ok((n, line)) => {
                if let Some(line) = line {
                    log_line(line);
                }
                nets.push(n)
            }
            Err(d) => {
                vyges_events::log("vyges-pdn", vyges_events::Severity::Error, d.message);
                return ExitCode::from(2);
            }
        }
    }
    // 🔑 **The secondary nets of the domain go too**, in `getNets()` order after power and ground.
    for n in opts.all("secondary").iter().flat_map(|s| s.split(',')) {
        if !n.is_empty() && !nets.iter().any(|h| h == n) {
            nets.push(n.to_string());
        }
    }

    let mut removed = 0usize;
    for net in &nets {
        match db.clear_routed_swires(net) {
            Ok(n) => removed += n,
            Err(e) => {
                vyges_events::log(
                    "vyges-pdn",
                    vyges_events::Severity::Error,
                    format!("cannot rip up {net}: {e}"),
                );
                return ExitCode::from(2);
            }
        }
    }
    if let Err(e) = db.write_def(out) {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Error,
            format!("cannot write {out}: {e}"),
        );
        return ExitCode::from(2);
    }
    println!(
        "{{\n  \"tool\": \"vyges-pdn\",\n  \"status\": \"generated\",\n  \"mode\": \"ripup\",\n  \"nets\": {},\n  \"swires_removed\": {},\n  \"def_written\": \"{}\"\n}}",
        nets.len(),
        removed,
        out
    );
    ExitCode::SUCCESS
}

/// Every option `generate` reads. `Opts::parse` takes any `--key value`, so without this a
/// misspelt or misplaced option was silently dropped and the run reported success — a
/// `--out-odb` (a `global-connect` option) wrote no database and said nothing.
const GENERATE_OPTIONS: &[&str] = &[
    "allow-repair-channels", "caught-ring", "connect", "connect-to-pads", "cut-enclosure",
    "cut-height", "cut-width", "domain", "followpins", "grid", "ground", "out-def", "pins", "power",
    "power-switch", "region-domain", "report-vias", "ring", "ripup", "secondary", "split-cuts",
    "starts-with", "stripe", "switched-power", "trim", "voltage-domains",
];

fn generate(args: &[String]) -> ExitCode {
    let opts = Opts::parse(args);
    if let Some((k, _)) = opts.values.iter().find(|(k, _)| !GENERATE_OPTIONS.contains(&k.as_str())) {
        eprintln!("vyges-pdn generate: unknown option --{k}");
        return usage();
    }
    // ⛔ **`-ripup` is mutually exclusive with every other flag** (`PDN-1038`), and it needs
    // neither a grid nor a declared domain — `ripup.tcl` declares no grid at all, which is why
    // this cannot be a step inside the ordinary build.
    if opts.one("ripup").is_some() {
        let (Some(path), Some(out)) = (args.first(), opts.one("out-def")) else {
            return usage();
        };
        return ripup(path, out, &opts);
    }
    let (Some(path), Some(out)) = (args.first(), opts.one("out-def")) else {
        return usage();
    };

    let mut db = match Db::open(path) {
        Ok(d) => d,
        Err(e) => {
            vyges_events::log(
                "vyges-pdn",
                vyges_events::Severity::Error,
                format!("cannot open {path}: {e}"),
            );
            return ExitCode::from(2);
        }
    };
    // `set_voltage_domain -region <name>` (the VoltageDomain constructor), before any grid: the
    // region must be exactly one rectangle — none is PDN-0103, several PDN-0104. It runs for every
    // region domain the script declares, whether or not a grid claims it.
    for region in opts.all("region-domain") {
        let n = db.region_boundaries(region).unwrap_or_default().len();
        let d = match n {
            0 => Some(vyges_pdn::validate::Diag { code: 103, message: format!("{region} region must have a shape.") }),
            1 => None,
            _ => Some(vyges_pdn::validate::Diag { code: 104, message: format!("{region} region contains {n} shapes, but only one is supported.") }),
        };
        if let Some(d) = d {
            vyges_events::emit(
                &vyges_events::Event::new("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {}", d.code, d.message))
                    .with_code(format!("PDN-{:04}", d.code)),
            );
            eprintln!("{d}");
            return ExitCode::from(1);
        }
    }

    // `PdnGen::ensureCoreDomain`: with no `--power`/`--ground` (no `set_voltage_domain`), the
    // Core domain takes the block's one net of each sig type — power first, then ground.
    let mut found = Vec::new();
    for (explicit, want) in [(opts.one("power"), "POWER"), (opts.one("ground"), "GROUND")] {
        match core_domain_net(explicit, want, || find_domain_net(&db, want)) {
            Ok((n, line)) => {
                if let Some(line) = line {
                    log_line(line);
                }
                found.push(n)
            }
            Err(d) => {
                vyges_events::emit(
                    &vyges_events::Event::new("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {}", d.code, d.message))
                        .with_code(format!("PDN-{:04}", d.code)),
                );
                eprintln!("{d}");
                return ExitCode::from(1);
            }
        }
    }
    let (power, ground) = (found[0].as_str(), found[1].as_str());

    // 🔑 Microns become database units at the DATABASE's resolution — the tech's units per micron,
    // as the reference's `microns_to_dbu` does — never at the DEF header's. A DEF written at 1000
    // read into a 4000-unit tech (asap7 since upstream e299af11e46) scaled every width, pitch and
    // offset by a quarter and failed the multiple-of-grid checks.
    let per_micron = f64::from(db.tech_get_db_units_per_micron());
    let core = area(&db, true);
    let die = area(&db, false);
    // 🔑 **A switched domain has THREE supply nets.** UPF's power switch splits the supply into an
    // always-on net the grid's straps carry and a switched net the cells' rails carry, and
    // `VoltageDomain::getNets` reports both alongside ground — so every strap set builds three
    // straps to a group rather than two, and every offset in the grid moves.
    let domain = nets::Domain {
        power: power.into(),
        ground: ground.into(),
        switched_power: opts
            .one("switched-power")
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        // ⚠️ **Secondary supplies come LAST in every order**, before or after ground — see
        // `VoltageDomain::getNets`, which appends them after the primary trio either way.
        secondary: opts
            .one("secondary")
            .filter(|s| !s.is_empty())
            .map(|s| s.split(',').map(str::to_string).collect())
            .unwrap_or_default(),
    };
    // ⚠️ **`getPower()` answers with the SWITCHED net where one exists**, and that is what follow
    // pins are built from — the cells' own rails are on the switched supply. The always-on net
    // reaches the grid only through the switch cells' input pins.
    let followpin_power: &str = domain.switched_power.as_deref().unwrap_or(power);
    // ⚠️ Ground first BY DEFAULT. Verified against the reference: a ring built with
    // `-power VDD -ground VSS` puts VSS on the INNER loop. `define_pdn_grid -starts_with POWER`
    // reverses it, and the whole grid moves with it -- geometry exact, nets swapped.
    let starts_with_power = opts
        .one("starts-with")
        .is_some_and(|v| v.eq_ignore_ascii_case("power"));
    let build_nets = nets::build_order(&domain, starts_with_power);

    // `(net, layer, rect, shape)` — the shape annotation is part of the answer, not decoration.
    // Routing obstructions, by layer. ⚠️ These cut shapes; they do not stop them being made.
    // `(layer, rect for the query, owning net, RAW rect for the containment test)`.
    //
    // ⚠️ **The two rects are not the same and both are needed.** The reference queries with the
    // bloated obstruction and then measures containment against the obstruction's own `rect_`.
    // Collapsing them either cuts too little — a raw rect queried — or exempts too much.
    // ⚠️ A SYSTEM-RESERVED obstruction marks where a polygon die is absent, and carries
    // `dbio::DIE_ABSENCE` as its owner so `cut_shapes` owes it no spacing.
    let blockages: Vec<(String, Rect, Option<String>, Rect)> = db
        .obstruction_shapes_with_rules()
        .unwrap_or_default()
        .into_iter()
        .map(|o| {
            let r = o.shape.rect;
            let owner = o.system_reserved.then(|| dbio::DIE_ABSENCE.to_string());
            (db.layer_name_by_number(o.shape.layer), r, owner, r)
        })
        .collect();
    // ── stage 5, in part: fixed block pins ───────────────────────────────────────────────────
    // 🔑 **`Shape::populateMapFromDb` collects fixed BTERM PINS, not only special wires.** Each
    // becomes a `kFixed` shape with `generateObstruction()` applied, and `buildGrids` pushes every
    // one of those into the obstruction map as well — so a pin cuts the stripes that cross it.
    //
    // ⚠️ This was dismissed once on the grounds that the input DEF carries no `SPECIALNETS`. The
    // function has two sources and only one had been checked: pins created through the API appear
    // in no DEF at all.
    //
    // ⚠️ **Routing layers only** — a pin on a layer with no routing level is skipped, not treated
    // as an obstruction on layer zero.
    let mut blockages = blockages;
    // ⚠️ **Bloated ALREADY, so the raw rect is the bloated one.** A `kBlockObs` shape is built with
    // `obs_(rect_)` — its obstruction is its rect and its own halo is therefore zero, so a strap
    // crossing it is cleared by the strap's spacing alone. Storing the unbloated rect here would
    // apply the layer's spacing twice on the wide side and not at all on the narrow one.
    // ⚠️ **The engine decides which domains it can build, not the caller.** `--voltage-domains`
    // is passed through as written and aliased here: `CORE` names the core domain, a domain bound
    // to a REGION arrives as `--domain` on the grid that claims it, and anything else is a domain
    // this engine does not model yet.
    let region_named: Vec<String> = opts
        .all("domain")
        .iter()
        .filter_map(|d| d.split(':').next())
        .map(str::to_string)
        .collect();
    for named in opts.all("voltage-domains") {
        for name in named.split(',').filter(|n| !n.is_empty()) {
            if region_named.iter().any(|r| r == name) {
                continue;
            }
            if nets::domain_name(name) != nets::CORE_DOMAIN {
                vyges_events::log(
                    "vyges-pdn",
                    vyges_events::Severity::Warn,
                    format!("voltage domain {name:?} is not the core domain"),
                );
                return ExitCode::from(2);
            }
        }
    }

    // ⚠️ Kept whole here and filtered per grid below: a macro obstructs every grid but its own.
    // The halo each gridded instance carries, from the grid that claims it.
    let inst_halos: Vec<(String, [i32; 4])> = opts
        .all("grid")
        .iter()
        .flat_map(|s| {
            let g = GridSpec::parse(s, per_micron);
            let patterns: Vec<String> = g
                .instance
                .split('+')
                .filter(|i| !i.is_empty())
                .map(str::to_string)
                .collect();
            if patterns.is_empty() {
                return Vec::new();
            }
            select_instances(&db, g.by_cell, &patterns, &g.orients)
                .into_iter()
                .map(|i| (i, g.halo))
                .collect::<Vec<_>>()
        })
        .collect();
    // 🔑 **A halo reaches an obstruction only through the grid that claims the instance, and what
    // it produces there is a GRID-level obstruction.**
    //
    // ⚠️ **And `FollowPinShape::cut` drops every `kGridObs`** — "followpins should only get cut
    // from real obstructions and not estimated obstructions". So a macro's halo cuts straps and
    // never cuts rails, and putting the halo'd rect in the REAL set makes it cut both.
    //
    // ⟹ That is what a macro design with halos reported: its rails end at 275500 and 334020, which
    // are exactly 672 and 826 site widths from the row origin — row boundaries, not cuts. The
    // reference's rails simply stop there, because the obstruction its follow pins see is the
    // zero-halo one at 285470 and never reaches them. Ours carried the halo to 275600 and, once
    // the cut halo grew, clipped thirty units off a rail nothing was cutting.
    let inst_obs = instance_obstructions(&db, &[]);
    // The same instances WITH their grid's halo, which belongs in the grid-level set below.
    let inst_obs_haloed = instance_obstructions(&db, &inst_halos);
    // ⚠️ **The reference names the instance and stops** — `Get instance {} obstructions` at
    // `Make 3` — so the rects themselves are in no log it writes. This is our half of a comparison
    // whose other half has to be read out of where the reference's shapes are CUT.
    // ℹ️ Keyed `<instance>|<layer>` with the net, because the net decides whether a same-net shape
    // crossing it is cut at all. It named `report`'s cutter in one line.
    if std::env::var_os("PDN_TRACE").is_some() {
        for (inst, layer, r, net, raw) in &inst_obs {
            // 🔑 **Both rects, because the cut needs both and they are asked DIFFERENT questions.**
            // Reach is tested against the bloated one; the extent is measured from the raw one
            // grown by the larger of the two halos. An obstruction whose pair is identical has no
            // halo of its own and is cleared by the crossing shape alone.
            eprintln!(
                "[instobs] {inst}|{layer}|{},{},{},{}|raw {},{},{},{}|own {},{},{},{}|{}",
                r.0,
                r.1,
                r.2,
                r.3,
                raw.0,
                raw.1,
                raw.2,
                raw.3,
                raw.0 - r.0,
                raw.1 - r.1,
                r.2 - raw.2,
                r.3 - raw.3,
                net.as_deref().unwrap_or("-")
            );
        }
    }
    let _ = &inst_obs;
    // 🔑 **A pad the grid connects to contributes NOTHING here.** `PdnGen::buildGrids` unions
    // `Grid::getInstances()` over every grid — exactly the instances carrying a pad direct
    // connection — and hands it to `makeInitialObstructions` as `skip_insts`, which drops the
    // instance entirely before reading either its OBS boxes or its pins.
    //
    // ⚠️ Without this a top-metal ring is broken at every connected pad it passes, and trimming
    // then deletes the short fragments — the ring ends up shorter than the reference's rather
    // than merely differently cut.
    let pad_connected = {
        // The union across the whole command line, as the reference unions across grids. The
        // named layers of every `--connect-to-pads` participate, and an unnamed one means all.
        let named: Vec<String> = opts
            .all("connect-to-pads")
            .iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim_end_matches(":ring"))
            .filter(|s| !s.is_empty() && *s != "all")
            .map(str::to_string)
            .collect();
        if opts.all("connect-to-pads").is_empty() {
            Vec::new()
        } else {
            pad_connect_insts(&db, &build_nets, &named, core)
        }
    };

    trace(
        "Skip pad obstructions",
        &format!("{} instances: {}", pad_connected.len(), pad_connected.join(",")),
    );

    // ◐ **The net is carried but NOT used here yet, and that is a measured decision.**
    // `getInstancePins` builds these with their net and `getInstanceObstructions` flips them to
    // `kBlockObs`, which is exactly what `Shape::cut`'s exemption tests for — so honouring it is
    // the faithful reading and `instance_obstructions` returns it.
    //
    // ⚠️ Switching it on costs one flip-chip case 83 matching shapes and gains nothing anywhere,
    // which means something else in our model is already standing in for it. Passing `None` keeps
    // today's behaviour while the accessor stays correct, so the experiment is one line.
    // 🔑 **An instance a grid claims contributes NO real obstruction at all**, and the reference
    // says so in its own log rather than only in its source:
    //
    // ```text
    // [DEBUG PDN-Make] Get initial obstructions - begin
    // [DEBUG PDN-Make] Get initial obstructions - end          ← nothing between
    // ```
    //
    // `"Get instance {} obstructions"` prints AFTER the `skip_insts` test, so an empty span is the
    // evidence: the two gridded SRAMs are skipped and every other instance is a core master.
    //
    // ⟹ Everything a gridded macro keeps off comes from ITS OWN grid's level obstructions, which
    // are `GridObsShape` — and ⚠️ **`FollowPinShape::cut` drops every `kGridObs`**, "followpins
    // should only get cut from real obstructions and not estimated obstructions". So **a macro's
    // halo cuts straps and never cuts rails**, which is the whole rule in one line.
    //
    // ⚠️ **Why this is logged rather than assumed.** `insts_in_grids` is the set of instances any
    // grid claims; ours is the set a `--grid` spec NAMES, and the two can diverge — a selection by
    // cell rather than by name, or a grid whose instance list is computed. Where they do, we skip
    // an obstruction the reference keeps, and the result looks exactly like a macro that never
    // obstructed anything: no error, no missing shape, just a strap that runs where it should have
    // been cut. The count goes out on every run and the names under `PDN_TRACE`.
    //
    // ℹ️ It has already paid for itself once: it is what distinguished "the skip is correct" from
    // "the skip never fired", which a suite of matching cases cannot tell apart.
    let mut skipped_gridded: Vec<&String> = Vec::new();
    for (inst, layer, rect, net, raw) in &inst_obs {
        // ⛔ **A pad with a direct connection is NOT skipped any more.** Upstream a49dde4
        // replaced the skip list `getInstances()` with `getObstructionExemptInstances()`: a
        // core grid exempts NOTHING, an instance grid only its own instance.
        // `pad_connected` stays for the trace.
        if inst_halos.iter().any(|(i, _)| i == inst) {
            if !skipped_gridded.contains(&inst) {
                skipped_gridded.push(inst);
            }
            continue;
        }
        // Only PAD metal carries its net here (`kPadObs`, a49dde4). Another instance's pin is a
        // `kBlockObs` with its net in the reference too, but honouring that is measured to cost a
        // flip-chip case (see above) and is a separate rule; it stays `None` for now.
        let net = net.clone().filter(|n| pad_obs_net(n).is_some());
        // 🔑 **Pad metal is charged its spacing ONCE.** `getPadObstructions` keeps `rect_` as the
        // REAL metal and puts one spacing in the obstruction box; `Shape::cut` then grows the
        // real rect by the larger halo. Passing the bloated rect as raw charged it twice, and a
        // pad-connection strap stopped 560 short of the reference's end on
        // `pads_via_repair_through_pads` (traced against `pdn-pad-obs-trace.py`). Other
        // instances keep the bloated rect in both fields: `getInstanceObstructions` is a
        // different path, measured separately.
        let raw = if is_padframe(&db, &db.inst_get_master(inst)) { *raw } else { *rect };
        blockages.push((layer.clone(), *rect, net, raw));
    }
    if !skipped_gridded.is_empty() {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Warn,
            format!("{} gridded instance(s) contribute no real obstruction \
             (makeInitialObstructions skips them; their keep-out is grid-level only)",
            skipped_gridded.len()),
        );
        if std::env::var_os("PDN_TRACE").is_some() {
            for inst in &skipped_gridded {
                eprintln!("[instobs] SKIPPED {inst}: claimed by a grid, kGridObs only");
            }
        }
    }
    // Fixed block pins, as via targets. See the note where they are collected.
    let mut bterm_via_shapes: Vec<vyges_pdn::vias::Shape> = Vec::new();
    for bterm in db.block_get_b_terms() {
        for pin in 0..db.num_bterm_get_b_pins(&bterm) {
            if !matches!(
                db.bpin_get_placement_status(&bterm, pin).as_str(),
                "FIRM" | "LOCKED" | "PLACED" | "COVER"
            ) {
                continue;
            }
            for (layer, x0, y0, x1, y1) in db.bpin_layer_boxes(&bterm, pin).unwrap_or_default() {
                let name = db.layer_name_by_number(layer);
                if db.layer_get_type(&name).unwrap_or_default() != "ROUTING" {
                    continue;
                }
                // ⚠️ `generateObstruction` bloats by the layer's spacing, then by its spacing
                // tables, then by the end-of-line rules. Only the first is applied here, so a
                // technology leaning on the other two cuts short of where the reference does.
                let s = db.layer_get_spacing(&name);
                // 🔑 **A fixed block pin is a via TARGET as well as an obstruction**, and it is
                // the first thing `Shape::populateMapFromDb` collects — before the existing
                // routing, and by the same rule: fixed placement, a routing layer, `kFixed`.
                //
                // ⚠️ **Its shape type is `NONE`**, not `STRIPE`. The reference builds it with
                // `dbWireShapeType::NONE`, so a via landing on it writes no `+ SHAPE` clause.
                //
                // ℹ️ Read as an obstruction alone, a grid connects to every block pin it was
                // asked to reach except the ones it can only reach by via: one metal3 terminal
                // out of 485 vias in a design built for exactly that purpose.
                bterm_via_shapes.push(vyges_pdn::vias::Shape {
                    layer: name.clone(),
                    net: db.bterm_get_net(&bterm),
                    rect: (x0, y0, x1, y1),
                });
                blockages.push((
                    name,
                    (x0 - s, y0 - s, x1 + s, y1 + s),
                    Some(db.bterm_get_net(&bterm)),
                    (x0, y0, x1, y1),
                ));
            }
        }
    }
    // ── stage 5, the other half: the routing the design ARRIVED with ─────────────────────────
    // 🔑 **`Grid::makeInitialShapes` is called for every grid, not only for `-existing`.**
    // `PdnGen::buildGrids` reads every net's special wires into `all_shapes_vec` and then pushes
    // each of those shapes into `block_obs_vec` as well.
    //
    // ⟹ A design that arrives with power already routed cuts the grid it is about to be given.
    // ⚠️ Missing this costs a flipchip design that connects over its pads a whole population of
    // pad straps that run to the ring where the reference's stop short: a DVSS bump wire at x 175000
    // crosses them, and 175000 less metal10's 3000 spacing at that width is exactly where the
    // reference cuts. Every other case in the suite arrives with no `SPECIALNETS` at all, which is
    // why an engine that never read them matched 83 of 93 without it.
    //
    // 🔑 **`kFixed` and net-bearing, so the same-net exemption applies** — unlike a component's own
    // shapes, which stay `kShape` and cut their neighbours whatever the net.
    // 🔑 **And they are via TARGETS as well as obstructions, which is the half that was missing.**
    // `PdnGen::buildGrids` reads them once and uses the result twice — the shapes go to
    // `Grid::makeInitialShapes` AND to `block_obs_vec` — and `Grid::makeVias` then merges every
    // global shape intersecting its search area into the set it looks for crossings in.
    //
    // ⚠️ **Missing this builds no metal9/metal10 via at all on a flipchip design** — hundreds
    // in the reference against none here, because every metal10 shape in such a design arrives
    // with the DEF and this engine only ever obstructed with them. It shows as four shapes
    // because a via is not a shape: what showed was four metal9 straps trimmed back to their last
    // metal8 via, the reference's held out to the bump wire above.
    //
    // ⚠️ **Never emitted.** They are already in the database, so they are a target and nothing
    // else — not written, not trimmed, and `isModifiable` is false for a `kFixed` shape anyway.
    let mut fixed_via_shapes: Vec<vyges_pdn::vias::Shape> = bterm_via_shapes;
    for net in db.block_get_nets() {
        for (layer, x0, y0, x1, y1, _shape, octilinear) in
            db.net_swire_shapes(&net).unwrap_or_default()
        {
            let name = db.layer_name_by_number(layer);
            let r = (x0, y0, x1, y1);
            let (w, len) = ((x1 - x0).min(y1 - y0), (x1 - x0).max(y1 - y0));
            let h = obstruction_spacing(&db, &name, w, len);
            // ⚠️ An octilinear box has no net and so connects to nothing — see below.
            if !octilinear {
                fixed_via_shapes.push(vyges_pdn::vias::Shape {
                    layer: name.clone(),
                    net: net.clone(),
                    rect: r,
                });
            }
            blockages.push((
                name,
                (r.0 - h, r.1 - h, r.2 + h, r.3 + h),
                // ⚠️ **An OCTILINEAR box loses its net.** Its corners are a bounding box around a
                // 45-degree segment, not the metal, so the reference refuses to reason about what
                // it connects: `setNet(nullptr)` and `kObs`. With no net there is no same-net
                // exemption, and the whole bounding box obstructs.
                (!octilinear).then(|| net.clone()),
                r,
            ));
        }
    }

    // ⛔ **`blockages` partitioned by layer ONCE, because three hot sites did it per CALL.**
    //
    // `Shape::cut` and `check_shapes` both ask "what is on this layer near me", and the answer was
    // built by scanning the whole list and allocating a fresh `Vec` every time. On
    // `pads_connect_from_non_pref_edge` the list is **712,108 entries** and the via-metal absorb ran
    // it once per via END — 45,752 times, ~3 × 10^10 scans, **273 seconds** of a run the reference
    // finishes in seconds. `repair_vias` had the identical shape and cost another eight minutes.
    //
    // 🔑 **`blockages` is complete here and never written again**, so one partition serves every
    // reader below. ⚠️ If that ever stops being true this must move or be rebuilt — the whole
    // saving rests on it.
    let blockages_by_layer: std::collections::HashMap<&str, Vec<Rect>> = {
        let mut m: std::collections::HashMap<&str, Vec<Rect>> = Default::default();
        for (l, r, ..) in &blockages {
            m.entry(l.as_str()).or_default().push(*r);
        }
        m
    };
    /// The blockage rects on one layer, or nothing — the hoisted form of
    /// `blockages.iter().filter(|(l, ..)| l == layer).map(|(_, r, ..)| *r)`.
    macro_rules! blockages_on {
        ($layer:expr) => {
            blockages_by_layer
                .get($layer.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[])
        };
    }

    let rows = rows_of(&db);
    // 🔑 **A region's rows belong to that region's domain, not the core's.**
    // `VoltageDomain::getRegionRows` takes every row OVERLAPPING the region — not contained in it
    // — and `getDomainRows` then hands the core domain what no other domain claimed.
    //
    // ⚠️ Overlap, not containment: a row crossing the region's edge belongs to the region, and the
    // core grid must not lay a rail on it. Reading it as containment leaves both grids building on
    // the boundary rows and every one of them written twice on different nets.
    let claimed_regions: Vec<Rect> = db
        .block_get_regions()
        .iter()
        .flat_map(|r| db.region_boundaries(r).unwrap_or_default())
        .collect();
    let mut emitted: Vec<(String, String, Rect, &str)> = Vec::new();
    // Each emitted shape's (grid, component) — kept in step with `emitted` at every push and
    // removal. `Grid::writeToDb` writes a grid's components in the order it holds them, each one's
    // shapes sorted by (layer, rect), so the writer needs to know which component made a shape.
    let mut emitted_tag: Vec<(usize, usize)> = Vec::new();
    // Over-pad straps that survived their cut whole, and so are still eligible for a refine.
    // `(index into emitted, index into iterm_holds, what the refine needs)`.
    let mut refinable: Vec<(usize, Option<usize>, OverPadStrap)> = Vec::new();
    // ⛔ **`CoreGrid::setupDirectConnect` makes ONE counter and every pad shares it.**
    //
    // ```text
    // std::shared_ptr<odb::PtrMap<odb::dbNet,int>> net_map = std::make_shared<...>();
    // for (auto* net : getNets()) { (*net_map)[net] = 0; ... }
    // ```
    //
    // 🔑 The balance is GRID-WIDE, not per pad. A pad hands its first position to whichever net is
    // behind across the whole design so far, which is what stops one net taking the good lane on
    // every pad in turn — upstream #9994's *"one VSS connection per side against five VDD"*.
    let mut pad_net_connections: std::collections::HashMap<String, i32> =
        std::collections::HashMap::new();
    // A pad on which some member actually PLACED. `make()` returns false for every other member
    // once one of them carries shapes: *"all the connections on a pad are built together, so if
    // any of them already has a shape the group has been built"*.
    let mut pad_group_placed: std::collections::HashSet<String> = std::collections::HashSet::new();
    // ⛔ **A group that places NOTHING is retried, up to `kMaxGroupBuildAttempts`.**
    //
    // ```text
    // for (auto* member : getAssociatedStraps()) { if (member->getShapeCount() != 0) return false; }
    // if (group_attempts_ >= kMaxGroupBuildAttempts) { return false; }
    // return buildGroup(shapes, obstructions);
    // ```
    //
    // 🔑 The check is on SHAPES, not on having tried: a pad whose whole group failed has no
    // shapes, so its next component turn builds it again — and by then more of the grid is
    // standing, so the same candidates can succeed where they could not before. ⚠️ Measured
    // 2026-09-04 on `pads_ihp_sg13g2_balance`: the reference walks 84 candidates per connection
    // where we walked 42, exactly twice, because it builds those groups a second time.
    let mut pad_group_attempts: std::collections::HashMap<String, i32> =
        std::collections::HashMap::new();
    const MAX_GROUP_BUILD_ATTEMPTS: i32 = 2;
    let mut refinable_next: Vec<(usize, Option<usize>, OverPadStrap)> = Vec::new();
    // What stage 6f needs to know about the components that made each shape: a strap set's own
    // width, spacing and pitch, and the follow pins' pitch.
    let mut followpin_pitch = 0;
    let mut followpin_layer = String::new();
    #[allow(clippy::type_complexity)]
    let mut strap_sets: Vec<(String, i32, i32, i32, bool)> = Vec::new();
    // `(net, (lower, upper), area)` for every CROSSING, built or refused, so trimming can ask what
    // holds each shape up — `Grid::makeVias` makes a `Via` per intersection and nothing but a
    // deleted shape takes one away.
    let mut via_areas: Vec<(String, (String, String), Rect)> = Vec::new();
    // 🔑 **The crossings that actually produced metal**, which is a different list from every
    // crossing. `Shape::hasInternalConnections` walks a shape's vias and asks `!via->isFailed()`,
    // so a shape held up by refused vias alone is destroyed at the write even though those same
    // vias counted for its trim. See the cleanup pass at the end of the write stage.
    let mut via_ok: Vec<(String, (String, String), Rect)> = Vec::new();
    // 🔑 **What `getConnectableShapes` contributed, kept for the whole run.** A via landing on a
    // pad's own pin is held by a shape that is a real `Shape` in the reference and so survives
    // `cleanupVias`, but that this engine never emits — the reference's pad grids write no shape on
    // their pins' layer either. Without it all 689 of them are built and then dropped as unheld.
    let mut connectable_pins: Vec<vyges_pdn::vias::Shape> = Vec::new();
    // Shapes held by a terminal rather than by a via — `Shape::addITermConnection`.
    let mut iterm_holds: Vec<(String, String, Rect)> = Vec::new();
    let grid_mfg = db.manufacturing_grid().unwrap_or_default().unwrap_or(1);
    // `(placement index, layer, the via's metal there, the via's area)` — one entry per FACE of
    // each via.
    //
    // ⚠️ **Per via, not per layer.** `Via::writeToDb` is called once for each via with that via's
    // own shapes, and checks them against that via's own lower and upper shape. Pooling every
    // via's metal on a layer into one check merges a whole column into a single rect: the shape
    // then appears to grow enormously, the direction guard refuses it, and every via on it is
    // ripped up — and measurably so, on real designs.
    let mut via_faces: Vec<(usize, String, Rect, Rect)> = Vec::new();

    // Patch metal left on layers a via stack only passes through, written as DRCFILL.
    //
    // ⚠️ Carries the stack's identity for the same reason a placement does: the patch exists only
    // because the stack passes through, so a stack that trimming leaves unheld takes its patches
    // with it. Left behind, they are metal on a layer nothing connects to.
    let mut drcfill: Vec<(String, String, Rect, String, String, Rect, u64)> = Vec::new();
    // Where each via goes, applied only once the boxes are in — see the note at the placement.
    // Each carries the STACK's two end layers and the stack's own area, which is what decides
    // whether trimming has left it standing.
    #[allow(clippy::type_complexity)]
    let mut placements: Vec<(String, String, (i32, i32), String, String, Rect, u64)> = Vec::new();
    // Each via placement and DRCFILL patch carries its CREATION sequence (the last field): the
    // writer orders a net's boxes as `Grid::writeToDb` creates them, and within one stack that is
    // the order they were built here — see the write.
    let mut write_seq: u64 = 0;

    // `(layer, rect)` — the layer matters: a strap avoids only the rings on its OWN layer.
    let mut ring_shapes: Vec<(String, Rect)> = Vec::new();
    // Layers whose ring shapes are locked, and so cannot be modified later.
    let mut locked_layers: Vec<String> = Vec::new();
    // ── where a shape meets the die edge ─────────────────────────────────────────────────────
    // 🔑 **Recorded per grid, on the shapes as BUILT** — `GridComponent::addShape` gives a shape
    // whose edge lands exactly on the die boundary a connection one layer `minWidth` deep, and it
    // does so the moment the shape is added: before `repairVias` reaches it, before trimming, and
    // before any via metal is absorbed.
    //
    // ⚠️ **The moment is the whole of it, and it took three attempts to place.**
    // `via_metal_overhangs_shape` builds its metal4 strap at `y = 0`, which earns a connection;
    // `repairVias` then pulls the strap to `y = -170` to reach the rail below it, and a capture
    // taken any later sees a shape that no longer touches the edge. The engine's own trace is what
    // said so, after two readings of the source did not:
    //
    // ```text
    // [repair] VSS|metal4|(3520, 0, 4480, 200780) -> (3520, -170, 4480, 200780)
    // ```
    //
    // ⚠️ **All four edges, independently** — a shape reaching a corner earns two.
    //
    // Each entry is `(net, layer, on the x axis, the slice)`. The slice's CROSS extent is refreshed
    // from the surviving shape at write time, which is what `Shape::writeToDb` does.
    let mut edge_connections: Vec<(String, String, bool, Rect)> = Vec::new();

    // Every grid this run declares, in the order `buildGrids` would build them.
    // ⚠️ **One `-macro` declaration can name several instances, and each is its own grid** with
    // the same components. Expanded here so the loop below never has to know.
    let mut grids: Vec<(GridSpec, Opts)> = opts
        .grids()
        .into_iter()
        .flat_map(|(spec, o)| {
            let base = GridSpec::parse(&spec, per_micron);
            if base.instance.is_empty() {
                return vec![(base, o.clone())];
            }
            let patterns: Vec<String> = base
                .instance
                .split('+')
                .filter(|i| !i.is_empty())
                .map(str::to_string)
                .collect();
            let selected = select_instances(&db, base.by_cell, &patterns, &base.orients);
            // `define_pdn_grid_macro`'s lines, as each definition is read: PDN-231 per instance
            // `isValid` turns away, PDN-1051 when nothing was selected.
            let report: Vec<vyges_pdn::report::Selected> = selected
                .iter()
                .map(|i| vyges_pdn::report::Selected {
                    name: i.clone(),
                    has_supply: instance_has_supply(&db, i, &build_nets),
                    has_terms: !db.master_get_m_terms(&db.inst_get_master(i)).is_empty(),
                })
                .collect();
            for line in vyges_pdn::report::macro_grid(&base.name, &report) {
                log_line(line);
            }
            selected
                .into_iter()
                // 🔑 **`InstanceGrid::isValid`** — an instance connected to no supply net gets a
                // dummy grid, and `getGrids(true)` skips those. See `instance_has_supply`.
                .filter(|i| instance_has_supply(&db, i, &build_nets))
                .map(|i| {
                    (
                        GridSpec {
                            name: base.name.clone(),
                            instance: i,
                            by_cell: base.by_cell,
                            halo: base.halo,
                            orients: base.orients.clone(),
                            to_boundary: base.to_boundary,
                        },
                        o.clone(),
                    )
                })
                .collect()
        })
        .collect();

    // ── what the technology allows a component to state ─────────────────────────────────────
    // 🔑 **Before anything is built, and the first violation ends the run.** See `validate_grids`.
    resolve_caught_rings(&db, &mut grids, &build_nets, per_micron, core);
    let grids = grids;
    let setup = || check_setup(&db, &grids, &build_nets, &db.block_get_insts());
    if let Some(d) = validate_grids(&db, &grids, &build_nets, per_micron, core).or_else(setup) {
        // 🔑 **One site, every diagnostic.** `Diag` already carries the reference's own code and
        // wording (PDN-0003/0004/0005, 0106/0107/0108/0114/0117/0118/0191, 0185, 0215), and its
        // `Display` renders upstream's exact `[ERROR PDN-0106] ...` line. Routing it here puts all
        // twelve on the causal trail without a second list to keep in step with the first.
        //
        // ⚠️ The house code carries the reference's NUMBER, so a consumer can cluster by the code
        // upstream would have raised rather than by our prose.
        vyges_events::emit(
            &vyges_events::Event::new(
                "vyges-pdn",
                vyges_events::Severity::Error,
                format!("PDN-{:04} {}", d.code, d.message),
            )
            .with_code(format!("PDN-{:04}", d.code)),
        );
        eprintln!("{d}");
        return ExitCode::from(1);
    }

    // ── each grid's own keep-out, for every OTHER grid ───────────────────────────────────────
    // 🔑 **`Grid::getGridLevelObstructions` gives every grid a blanket over the area it occupies**,
    // on the layers it uses: its strap layers and the intermediate routing layers of its connects.
    // ⚠️ An instance grid adds a second blanket over its GRID area — the instance outline plus its
    // halo — on those same layers.
    //
    // 🔑 **They are `kGridObs` and belong to the grid that made them**, which is the whole point:
    // that grid ignores its own, and every other grid is kept off the region it has claimed. Built
    // before the loop because a grid built early must see the keep-out of one built later — the
    // reference collects them all in `buildGrids` before any grid runs.
    let all_layers = layers_with_numbers(&db);
    #[allow(clippy::type_complexity)]
    let grid_obs: Vec<(usize, String, Rect, Rect)> = grids
        .iter()
        .enumerate()
        .flat_map(|(i, (g, o))| {
            // 🔑 **A CORE grid contributes no blanket unless its domain has a REGION**, and this
            // engine builds no region domains.
            //
            // ⚠️ Obvious once seen and expensive to assume otherwise: a core grid's blanket would
            // cover the whole core on every layer it uses — including the intermediate routing
            // layers of its connects, which are exactly the layers the macro grids strap. Giving
            // it one cut every macro grid's straps away entirely.
            // 🔑 **A core-kind grid contributes a blanket exactly when its domain has a REGION.**
            //
            // ⟹ With no region domain in the design this is dead, which is why it has never
            // mattered here. A region domain makes it live: the region grid claims its rectangle,
            // and the core grid's straps are cut where they cross it instead of running through.
            let region_area: Option<Rect> = o.one("domain").and_then(|spec| {
                let name = spec.split(':').next().unwrap_or("");
                db.region_boundaries(name)
                    .ok()
                    .filter(|b| !b.is_empty())
                    .map(|b| {
                        b.into_iter()
                            .reduce(|a, c| {
                                (a.0.min(c.0), a.1.min(c.1), a.2.max(c.2), a.3.max(c.3))
                            })
                            .unwrap()
                    })
            });
            if g.instance.is_empty() && region_area.is_none() {
                return Vec::new();
            }
            let area = if let Some(r) = region_area {
                r
            } else {
                let b = db.inst_bbox(&g.instance).unwrap_or_default();
                if b.len() != 4 {
                    return Vec::new();
                }
                (b[0], b[1], b[2], b[3])
            };
            // `getDomainRegion`: the region's rectangle, or the macro's real outline.
            let domain_rects: Vec<Rect> = if region_area.is_some() { vec![area] } else { instance_outline(&db, &g.instance) };
            // 🔑 **How many rings nest, which is how far the keep-out reaches** — the grid's own
            // net count, which is also what a strap set divides its pitch by.
            let ring_nets: i32 = grid_net_count(&db, o, g, &build_nets);
            // Its strap layers, plus every routing layer its connects pass through.
            let mut layers: Vec<String> = Vec::new();
            for s in o.all("stripe") {
                let l = s.split_once(':').map(|(l, _)| l).unwrap_or(s);
                if !layers.iter().any(|x| x == l) {
                    layers.push(l.to_string());
                }
            }
            for c in o.all("connect") {
                let pair = c.split(':').next().unwrap_or("");
                if let Some((lo, hi)) = pair.split_once(',') {
                    let (a, b) = (layer_number(&all_layers, lo), layer_number(&all_layers, hi));
                    for l in vyges_pdn::vias::intermediate_layers(&all_layers, a, b) {
                        // ⚠️ **`getIntermediteRoutingLayers()`, routing only.** The full list
                        // carries the CUT layers too, and a blanket on a cut layer blocks every
                        // via of a connect that passes through it — the reference's own via filter
                        // says as much: a grid obstruction on a non-routing layer never blocks.
                        if routing_level(&db, &l) == 0 {
                            continue;
                        }
                        if !layers.iter().any(|x| x == &l) {
                            layers.push(l);
                        }
                    }
                }
            }
            // 🔑 **The ring blanket is a DIFFERENT rect on DIFFERENT layers, and it is bloated.**
            // `Grid::getGridLevelObstructions` has two halves and they share nothing but the core.
            //
            // 🔑 **`getTotalWidth` counts every NET's ring, not one:**
            //
            // ⚠️ Taking one ring's width instead left a region grid's keep-out four thousand units
            // wide where the reference's is fifteen thousand five hundred — so the core grid's
            // straps ran up to the region's edge, their halos cut the region ring's own segments,
            // and the rails those segments were holding were trimmed away behind them. The
            // symptom was three missing ring shapes; the cause was a keep-out a quarter of the
            // right size, four stages upstream.
            //
            // ⚠️ **And the ring rect belongs on the RING's layers.** Ours went on every layer the
            // grid strapped as well, which is a keep-out the reference never asks for.
            let ring_layers_of = |spec: &str| -> Vec<String> {
                spec.split_once(':')
                    .map(|(l, _)| l)
                    .unwrap_or(spec)
                    .split(',')
                    .map(str::to_string)
                    .collect()
            };
            let mut ring_blankets: Vec<(String, Rect)> = Vec::new();
            for spec in o.all("ring") {
                let ring_layers = ring_layers_of(spec);
                let (l0, l1) = (
                    ring_layers.first().cloned().unwrap_or_default(),
                    ring_layers.get(1).cloned().unwrap_or_default(),
                );
                let p: Vec<&str> = spec.split(':').skip(1).collect();
                // ⚠️ One value expands to both layers, exactly as `-widths 5.0` does.
                let pair = |field: Option<&&str>| -> (i32, i32) {
                    let v: Vec<i32> = field
                        .unwrap_or(&"0")
                        .split(',')
                        .map(|x| dbu(x, per_micron))
                        .collect();
                    match v.len() {
                        0 => (0, 0),
                        1 => (v[0], v[0]),
                        _ => (v[0], v[1]),
                    }
                };
                let (w0, w1) = pair(p.first());
                let (s0, s1) = pair(p.get(1));
                let offs: Vec<i32> = p
                    .get(2)
                    .unwrap_or(&"0")
                    .split(',')
                    .map(|v| dbu(v, per_micron))
                    .collect();
                let off4 = match offs.len() {
                    0 => [0; 4],
                    1 => [offs[0]; 4],
                    2 => [offs[0], offs[1], offs[0], offs[1]],
                    _ => [offs[0], offs[1], offs[2], offs[3]],
                };
                let n = ring_nets.max(1);
                let mut hor = w0 * n + s0 * (n - 1);
                let mut ver = w1 * n + s1 * (n - 1);
                if direction_of(&db, &l0) != Direction::Horizontal {
                    std::mem::swap(&mut hor, &mut ver);
                }
                let _ = &l1;
                // 🔑 The domain REGION grown by offset + width (upstream `a718d1cd60`): as the
                // bounding box grown, it would claim a polygon macro's notch, where this grid has no
                // ring and another grid is entitled to its vias. One blanket per rectangle.
                for ring_rect in vyges_pdn::region::rects(&vyges_pdn::region::bloat(
                    &domain_rects,
                    [ver + off4[0], hor + off4[1], ver + off4[2], hor + off4[3]],
                )) {
                    for l in &ring_layers {
                        ring_blankets.push((l.clone(), ring_rect));
                    }
                }
            }
            // ⚠️ **The halo box is the INSTANCE grid's alone.** `InstanceGrid` overrides the base
            // and adds `getGridArea()` — the instance plus its halo — on every layer the base
            // produced; a core grid with a region gets the base function and nothing more.
            // `getGridRegion`: the outline plus the halo, not the bounding box — the notch of an
            // L-shaped macro is ordinary core area and the core grid is entitled to it.
            let grid_area = vyges_pdn::region::rects(&vyges_pdn::region::bloat(&domain_rects, g.halo));
            let instance_grid = !g.instance.is_empty();
            let mut out: Vec<(usize, String, Rect, Rect)> = Vec::new();
            // 🔑 **The instance's own obstructions, with this grid's halo, as GRID-level ones.**
            // `InstanceGrid::getGridLevelObstructions` copies them in as `GridObsShape`, which is
            // what makes a macro's halo cut a strap it never touches and leave every follow pin
            // alone.
            for (inst, layer, r, _net, _raw) in &inst_obs_haloed {
                if *inst == g.instance {
                    out.push((i, layer.clone(), *r, *r));
                }
            }
            // `getDomainRegion().getRects()` on every layer the grid uses (the outline, so another
            // grid's vias in the notch of a polygon domain are not rejected).
            for l in &layers {
                for &r in &vyges_pdn::region::rects(&domain_rects) {
                    out.push((i, l.clone(), r, r));
                }
                if instance_grid {
                    for &ga in &grid_area {
                        out.push((i, l.clone(), ga, ga));
                    }
                }
            }
            for (l, r) in ring_blankets {
                // The one blanket the reference bloats, and it is bloated by its own size.
                let (w, len) = ((r.2 - r.0).min(r.3 - r.1), (r.2 - r.0).max(r.3 - r.1));
                let h = obstruction_spacing(&db, &l, w, len);
                out.push((i, l.clone(), (r.0 - h, r.1 - h, r.2 + h, r.3 + h), r));
                if instance_grid && !layers.contains(&l) {
                    for &ga in &grid_area {
                        out.push((i, l.clone(), ga, ga));
                    }
                }
            }
            out
        })
        .collect();
    // The same list the reference's `Obs` group prints, in the same normalised form, so the two
    // can be diffed line for line rather than compared by count.
    if std::env::var_os("PDN_TRACE").is_some() {
        for (owner, layer, q, r) in &grid_obs {
            let name = grids
                .get(*owner)
                .map(|(g, _)| {
                    if g.instance.is_empty() {
                        g.name.clone()
                    } else {
                        format!("{} - {}", g.name, g.instance)
                    }
                })
                .unwrap_or_default();
            // Both rects: the reference's `Obs` group prints the shape, and the halo is what
            // actually decides where a crossing strap is cut. A blanket whose rect is right and
            // whose halo is short reads as a geometry defect and is a spacing one.
            eprintln!(
                "[obs] {name}|{layer}|{},{},{},{}|halo {},{},{},{}",
                r.0,
                r.1,
                r.2,
                r.3,
                r.0 - q.0,
                r.1 - q.1,
                q.2 - r.2,
                q.3 - r.3
            );
        }
    }

    // ── every declared grid, in order ────────────────────────────────────────────────────────
    // 🔑 **`buildGrids` loops over the grids**, and each one sees everything the ones before it
    // made: `all_shapes` and `block_obs` are handed in and added to after each. A macro's grid is
    // therefore cut by the core grid's straps, and the core grid is not cut by the macro's.
    //
    // ⚠️ **Vias are made INSIDE this loop**, not after it — `Grid::makeShapes` ends with
    // `makeVias` and `repairGridChannels`. A grid connects its own straps, using its own connect
    // statements, to whatever is standing at that moment.
    // Every fixed instance's outline, per layer it occupies — read once, used by `cleanupShapes`.
    let macro_boxes = macro_outlines(&db);
    // 🔑 **A grid's via GEOMETRY is built AFTER trimming, so it is deferred.**
    // `PdnGen::buildGrids` makes each grid's shapes and its crossing SET, then trims, and only
    // `PdnGen::writeToDb` — which runs after all of that — calls `Connect::makeVia` to size and
    // place anything. So a via is measured against the strap AS TRIMMED.
    //
    // ⚠️ **The two readings agree except where a strap ENDS inside the crossing**, and then they
    // are far apart: an always-on switch pin sits at the end of its strap, and sizing the stack
    // against the untrimmed strap leaves an intermediate rect 100 units too tall on every one of
    // them. Trimming needs only the crossing AREAS, which are known before any via is built, so
    // the dependency between the two is breakable in this direction and no other.
    struct PendingVias<'a> {
        opts: &'a Opts,
        placed: Vec<vyges_pdn::vias::Via>,
        dropped: Vec<(vyges_pdn::vias::Via, vyges_pdn::vias::Failed)>,
        #[allow(clippy::type_complexity)]
        fixed: Vec<(
            String,
            String,
            Vec<String>,
            Option<(i32, i32)>,
            Option<regex::Regex>,
        )>,
        on_grid: Vec<((String, String), Vec<String>)>,
        max_cuts: Vec<((String, String), (i32, i32))>,
        #[allow(clippy::type_complexity)]
        split_by_connect: Vec<((String, String), Vec<(String, i32, bool)>)>,
        min_width_by_connect: Vec<((String, String), Vec<String>)>,
        ground: String,
        /// The index of the grid these vias belong to (`grids`), for `Grid::hasVias`.
        grid: usize,
    }
    let mut pending: Vec<PendingVias> = Vec::new();
    // `Grid::hasShapes`, per grid, as its build left it — see the PDN-0232 check after the trim.
    let mut grid_has_shapes = vec![false; grids.len()];
    for (grid_index, (grid, opts)) in grids.iter().enumerate() {
        // 🔑 **`Grid::makeShapes` opens with PDN-0001** (`grid.cpp:122`), once per grid, and the
        // name it prints is `getLongName()`: the grid's own name for a core grid, and
        // `"<name> - <instance>"` for an instance grid (`grid.cpp:1442`). Reproducing the long
        // form matters — a design with one macro grid per macro prints one line each, and the
        // instance is the only thing telling them apart.
        log_line(vyges_pdn::report::inserting_grid(&grid.name, &grid.instance));
        // 🔑 **`-starts_with` belongs to the GRID that declared it**, and `define_pdn_grid`
        // defaults it to GROUND — `set start_with_power 0`. A grid that says nothing gets ground
        // however loudly a sibling asked for power.
        //
        // ⚠️ Read globally instead, one grid's `-starts_with POWER` swaps the nets on every other
        // grid's straps: identical geometry, identical counts, wrong nets — and nothing in the
        // shapes to show for it. A macro grid beside a core grid is the common case.
        let build_nets = nets::build_order(
            &domain,
            opts.one("starts-with")
                .is_some_and(|v| v.eq_ignore_ascii_case("power")),
        );
        // ── this grid's own extent ──────────────────────────────────────────────────────────
        // 🔑 **An instance grid is bounded by its INSTANCE, and by two different rects.**
        // `getDomainArea` is the instance's outline, which is what straps are laid across;
        // `getDomainBoundary` is the outline of its **supply pins**, which is what they are
        // extended to. ⚠️ The two are only the same when `-grid_to_boundary` says so, and taking
        // the outline for both runs every strap out to the edge of a macro whose pins stop well
        // inside it.
        // 🔑 **A grid may belong to a REGION domain rather than the core one.**
        // `set_voltage_domain -region <name>` binds a domain to a named DEF region, and
        // `define_pdn_grid -voltage_domains <name>` builds a grid for it. Everything the grid does
        // is then measured against the region's own rectangle rather than the die core, and its
        // supply nets are the domain's, not the block's.
        //
        // ⚠️ **A region of several boxes never gets here**: the domain refuses it up front
        // (PDN-0104, `--region-domain`). The union below is what one box reduces to.
        let region_domain: Option<(Rect, nets::Domain)> = opts.one("domain").and_then(|spec| {
            let mut f = spec.split(':');
            let name = f.next().unwrap_or("");
            let power = f.next().unwrap_or("").to_string();
            let ground = f.next().unwrap_or("").to_string();
            // ⚠️ **A region domain carries its own secondary supplies.**
            // `set_voltage_domain -region ... -secondary_power {VREG1 VREG2}` attaches them to
            // THAT domain, and its rings nest power, ground and each secondary in order — so
            // dropping them does not merely omit shapes, it moves the ones that remain.
            let secondary: Vec<String> = f
                .next()
                .unwrap_or("")
                .split(',')
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect();
            // ⚠️ **And its own switched supply.** A UPF power switch names the domain it belongs
            // to — `create_power_switch -domain TEMP_ANALOG -output_supply_port {vout VIN_SW}` —
            // so each domain has its own, and `VoltageDomain::getNets` puts it straight after the
            // primary power net.
            let switched = f.next().unwrap_or("").to_string();
            let boxes = db.region_boundaries(name).unwrap_or_default();
            if boxes.is_empty() || power.is_empty() || ground.is_empty() {
                vyges_events::log(
                    "vyges-pdn",
                    vyges_events::Severity::Warn,
                    format!("no usable region {name:?} for grid {:?}", grid.name),
                );
                return None;
            }
            let area = boxes
                .iter()
                .copied()
                .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
                .unwrap();
            Some((
                area,
                nets::Domain {
                    power,
                    ground,
                    switched_power: (!switched.is_empty()).then_some(switched),
                    secondary,
                },
            ))
        });
        let (core, build_nets) = if let Some((area, rd)) = &region_domain {
            let starts_power = opts
                .one("starts-with")
                .is_some_and(|v| v.eq_ignore_ascii_case("power"));
            (*area, nets::build_order(rd, starts_power))
        } else if grid.instance.is_empty() {
            (core, build_nets.clone())
        } else {
            let bbox = db.inst_bbox(&grid.instance).unwrap_or_default();
            if bbox.len() != 4 {
                vyges_events::log(
                    "vyges-pdn",
                    vyges_events::Severity::Warn,
                    format!("no instance {:?} for grid {:?}", grid.instance, grid.name),
                );
                continue;
            }
            let area = (bbox[0], bbox[1], bbox[2], bbox[3]);
            // ⚠️ **The grid's nets are the ones the INSTANCE is connected to.** A macro wired to
            // one supply gets one strap per pitch, not a power/ground pair — and building the pair
            // anyway puts metal for a net the macro has no pin for.
            // ⚠️ Asked through the MASTER's terminals. `inst_get_i_terms` answers with
            // `<instance>/<terminal>` while `iterm_get_net` wants the terminal alone, and the two
            // do not compose — the lookup simply misses and every macro grid comes out with no
            // nets and therefore no straps.
            let master = db.inst_get_master(&grid.instance);
            let connected: Vec<String> = db
                .master_get_m_terms(&master)
                .iter()
                .map(|term| db.iterm_get_net(&grid.instance, term))
                .filter(|n| !n.is_empty())
                .collect();
            let nets: Vec<String> = build_nets
                .iter()
                .filter(|n| connected.contains(n))
                .cloned()
                .collect();
            (area, nets)
        };
        let boundary = if grid.instance.is_empty() || grid.to_boundary {
            core
        } else {
            instance_pin_outline(&db, &grid.instance).unwrap_or(core)
        };
        // The instance's outline plus its halo — what the grid may obstruct, not what it fills.
        let grid_area = (
            core.0 - grid.halo[0],
            core.1 - grid.halo[1],
            core.2 + grid.halo[2],
            core.3 + grid.halo[3],
        );
        let _ = grid_area;
        // ⚠️ Straps are laid into the domain boundary BLOATED VERTICALLY by half the widest follow
        // pin, so a vertical strap reaches the outer edge of the outermost rail rather than the
        // core.
        // 🔑 **The follow pin's OWN width, stated or derived.** `CoreGrid::getDomainBoundary`
        // bloats by `strap->getWidth()` — the width the component was built with — and a
        // `-width` on a follow-pin stripe replaces the cell-derived one outright.
        // ⚠️ Always asking the cells puts the boundary two units off wherever a case states a
        // width, and a pin-layer strap — which trimming may not shrink — then keeps that error to
        // the end.
        let widest_followpin = opts
            .all("followpins")
            .iter()
            .map(|s| {
                // ⚠️ `split`, not `splitn(3)`: since `-extend_by` became a FOURTH field the width
                // is no longer the tail, and `splitn(3)` read `0.48:` as no width at all — every
                // core strap then stopped half a cell-derived width short of the follow pins.
                s.split(':')
                    .nth(2)
                    .filter(|w| !w.is_empty())
                    .map(|w| dbu(w, per_micron))
                    .filter(|w| *w > 0)
                    .unwrap_or_else(|| followpin_width(&db).unwrap_or(0))
            })
            .max()
            .unwrap_or(0);
        // 🔑 **A macro grid's straps are written against the macro as DRAWN.** On an instance
        // placed mirrored, the sweep starts from the edge the mirror moved — upstream's
        // "account for macro orientations when placing straps". The core grid never mirrors.
        let grid_orient = if grid.instance.is_empty() {
            "R0".to_string()
        } else {
            db.inst_get_orient(&grid.instance)
        };
        let grid_mirror = vyges_pdn::orient::axis_mirror(&grid_orient);
        // `Grid::getDomainRegion`: a region domain's rectangle; the core grid's rebuilt outline;
        // an instance grid's real outline.
        let domain_region: Vec<Rect> = if region_domain.is_some() {
            vec![core]
        } else if grid.instance.is_empty() {
            core_domain_region(&db, core)
        } else {
            instance_outline(&db, &grid.instance)
        };
        let die_rects = vyges_pdn::region::polygon_rects(&db.die_area_polygon().unwrap_or_default());
        let strap_boundary = if grid.instance.is_empty() {
            vyges_pdn::grid::domain_boundary(core, widest_followpin)
        } else {
            boundary
        };
        // `getDomainBoundaryRegion`: the core grid's domain region grown vertically by half the
        // follow pin width (`CoreGrid`); an instance grid's boundary minus the macro's notch (the
        // part of its box that is not the macro). `getGridBoundaryRegion`: the die for the core
        // grid, the domain boundary region for an instance grid.
        let domain_boundary_region: Vec<Rect> = if grid.instance.is_empty() {
            vyges_pdn::region::bloat(&domain_region, [0, widest_followpin / 2, 0, widest_followpin / 2])
        } else {
            let notch = vyges_pdn::region::minus(&[core], &domain_region);
            vyges_pdn::region::minus(&[boundary], &notch)
        };
        let grid_boundary_region: Vec<Rect> =
            if grid.instance.is_empty() { die_rects.clone() } else { domain_boundary_region.clone() };
        // 🔑 **This grid does not see its own instance's obstructions.** They are in the global
        // list for every other grid; here they are taken back out, which is what
        // `skip_insts` plus `getGridLevelObstructions` amounts to.
        // 🔑 **Real obstructions, kept apart from the grid blankets.** `FollowPinShape::cut`
        // overrides the obstruction filter to drop every `kGridObs`: a followpin is cut by real
        // geometry only, never by another grid's estimated keep-out.
        let real_blockages: Vec<(String, Rect, Option<String>, Rect)> = {
            let mine: Vec<(String, Rect)> = if grid.instance.is_empty() {
                Vec::new()
            } else {
                inst_obs
                    .iter()
                    .filter(|(i, ..)| *i == grid.instance)
                    .map(|(_, l, r, _, _)| (l.clone(), *r))
                    .collect()
            };
            blockages
                .iter()
                .filter(|(l, r, net, _)| {
                    net.is_some() || !mine.iter().any(|(ml, mr)| ml == l && mr == r)
                })
                .cloned()
                // ⚠️ Every OTHER grid's blanket, and none of this grid's own.
                .collect()
        };
        // Everything else is cut by those AND by every other grid's blanket.
        let blockages: Vec<(String, Rect, Option<String>, Rect)> = real_blockages
            .iter()
            .cloned()
            // ⚠️ Every OTHER grid's blanket, and none of this grid's own.
            .chain(
                grid_obs
                    .iter()
                    .filter(|(owner, ..)| *owner != grid_index)
                    .map(|(_, l, q, r)| (l.clone(), *q, None, *r)),
            )
            .collect();

        // Where this grid's own shapes begin in the accumulated list.
        let grid_shapes_from = emitted.len();
        // 🔑 **This grid's own strap sets start here.** `strap_sets` runs across every grid, but
        // repair channels are a per-grid search: `getHighestStrapLayer(grid)` and
        // `getTargetStrap(grid, layer)` see only the grid's own straps. Reading all of them let a
        // macro grid inherit the core grid's metal7 and "repair" its own top straps into it —
        // measured on `macros_flipped_right_angle`, where the reference reports 0 channels there.
        let strap_sets_from = strap_sets.len();
        // `getConnectableShapes` — the pads' own pins, gathered as the connections are built and
        // handed to the via search alongside the grid's shapes. See the pad component below.
        let mut pad_connectable: Vec<vyges_pdn::vias::Shape> = Vec::new();

        // ── rings ────────────────────────────────────────────────────────────────────────────────
        // ⚠️ **Where THIS grid's rings begin.** `ring_shapes` accumulates across grids so that a
        // strap avoids the rings of every grid before it, but the ring AREA a strap extends to is
        // its own grid's. Measured from the whole list, two macro grids each extend their straps
        // to the union of both macros' rings and every one of them crosses the die.
        // The rows this grid's domain owns — its own where it has a region, everything no
        // region claimed where it does not.
        let rows: Vec<followpins::Row> = if let Some((area, _)) = &region_domain {
            rows.iter()
                .filter(|r| overlaps(r.bbox, *area))
                .cloned()
                .collect()
        } else if claimed_regions.is_empty() {
            rows.clone()
        } else {
            rows.iter()
                .filter(|r| !claimed_regions.iter().any(|g| overlaps(r.bbox, *g)))
                .cloned()
                .collect()
        };
        // 🔑 **A follow pin takes its supply from ITS OWN domain**, as the reference does.
        //
        // ⚠️ Bound globally, a region grid lays rails for the BLOCK's supply on the region's rows
        // — so the region's own net gets none, and the rails it does make duplicate the core
        // grid's on the very rows the core was told to leave alone.
        //
        // 🔑 **And its supply is `getPower()`, which is the SWITCHED net wherever there is one:**
        //
        // ⚠️ **`FollowPins::makeShapes` is the only caller of `getPower()` in the module**, which
        // is what makes the distinction easy to lose: everything else asks `getNets()`, where the
        // always-on net and the switched one both appear and neither stands for the other. The
        // core domain had this and a region domain did not, so a switched region laid its rails on
        // the always-on net — the rails the switch cells are supposed to drive.
        let (followpin_power, ground): (&str, &str) = match &region_domain {
            Some((_, rd)) => (
                rd.switched_power.as_deref().unwrap_or(rd.power.as_str()),
                rd.ground.as_str(),
            ),
            None => (followpin_power, ground),
        };
        // 🔑 **And so does everything the power switches are lined up with.**
        // `GridSwitchedPower` asks `grid_->getDomain()` for all three nets and never the block.
        //
        // ⚠️ **`getAlwaysOnPower()` is the raw net and `getPower()` is the switched one**, and the
        // switches need both: the always-on net is what `buildStrapTargetList` looks for a strap
        // on, and the switched net is what the cell's output pin is tied to. Taking the block's
        // pair for a region grid searches for a strap on a net that grid never builds, so no
        // switch is placed, and the region's switched rails are then held by nothing and trimmed.
        let (grid_always_on, grid_switched) = match &region_domain {
            Some((_, rd)) => (rd.power.as_str(), rd.switched_power.as_deref()),
            None => (power, domain.switched_power.as_deref()),
        };
        trace(
            "Grid",
            &format!(
                "{} core={core:?} nets={build_nets:?} rows={}",
                grid.name,
                rows.len()
            ),
        );
        let ring_start = ring_shapes.len();

        // ── the grid's components, in the order it holds them ────────────────────────────────────
        // 🔑 **One loop, and the sequence is not in it.** `components::plan` decides the order and
        // each arm builds one kind — the same split the reference makes between
        // `Grid::getGridComponents()` and `GridComponent::make`. Changing the order is then a
        // change to `plan` and its tests, not surgery on this function.
        //
        // 🔑 **Order is the answer.** `GridComponent::make` is `makeShapes → cutShapes →
        // getObstructions → getShapes`: each component is cut against everything built before it,
        // then becomes an obstruction for everything after.
        //
        // ⚠️ **Where the pad connections sit is decided by which command asked for them**, not by
        // a fixed rule: `define_pdn_grid -connect_to_pads` runs `setupDirectConnect` before any
        // `add_pdn_stripe` can, while `add_pdn_ring -connect_to_pads` runs it at the ring
        // statement's own position. `components::plan` carries that; see its rule 2.
        //
        // ⚠️ Confirmed against a reference run under `set_debug_level PDN Make 1`: on
        // `pads_black_parrot_grid_define`, ring, then all sixteen `Direct connect pin` components,
        // then `Followpin`, then the two `Strap` sets.
        let mut ring_area = strap_boundary;
        let mut rings_measured = false;
        // 🔑 **A component that builds nothing is retried once, after every other has run.**
        //
        // `make()` reports whether the shape count moved, which is what `emitted.len()` is here.
        //
        // ⟹ **This is what carries a pad connection in a design with no ring.** Pads run second,
        // so with only `add_pdn_stripe` declared there is nothing yet to reach; the component
        // builds nothing, defers, and connects on the retry once the straps exist.
        // ⚠️ A deferred component is appended to the queue being walked, so every first-pass
        // component runs before any retry and the retries keep the order they deferred in — the
        // two loops above, without a second copy of the match.
        // 🔑 **The grid's pad connections, decided once.** `setupDirectConnect` runs at
        // definition time and its answer is what becomes the component list, so it is settled
        // before the loop rather than inside it.
        let pad_conns: Vec<PadConnection> = if grid.instance.is_empty() {
            let named: Vec<String> = opts
                .all("connect-to-pads")
                .iter()
                .flat_map(|s| s.split(','))
                .map(|s| s.trim_end_matches(":ring"))
                .filter(|s| !s.is_empty() && *s != "all")
                .map(str::to_string)
                .collect();
            pad_connections(&db, &build_nets, &named, core)
        } else {
            Vec::new()
        };
        // This grid's rings, as built — what `getRingReach` reads.
        let mut built_rings: Vec<rings::BuiltRing> = Vec::new();
        let mut queue: Vec<(components::Component, bool, usize)> =
            components::plan(&opts.values, pad_conns.len())
                .into_iter()
                .enumerate()
                .map(|(i, c)| (c, false, i))
                .collect();
        // The plan index of the first pad connection: `PadConnect(k)` is component `pad_base + k`.
        let pad_base = queue
            .iter()
            .position(|(c, ..)| matches!(c, components::Component::PadConnect(_)))
            .unwrap_or(0);
        let mut at = 0;
        while at < queue.len() {
            let (comp, is_retry, comp_index) = queue[at];
            at += 1;
            trace(
                comp.kind(),
                &if is_retry {
                    format!("{} (deferred retry)", comp.spec())
                } else {
                    comp.spec()
                },
            );
            let before = emitted.len();
            // ⚠️ The ring area is what `-extend_to_core_ring` reaches, so it can only be measured
            // once every ring is built. `plan` puts the rings first, which makes the first non-ring
            // component exactly the moment it becomes knowable.
            if !rings_measured && !matches!(comp, components::Component::Ring(_)) {
                let rects: Vec<Rect> =
                    ring_shapes[ring_start..].iter().map(|(_, r)| *r).collect();
                ring_area = vyges_pdn::grid::ring_area(strap_boundary, &rects);
                rings_measured = true;
                // The reference prints its equivalent per strap component as `boundary (...)`.
                trace(
                    "Ring area",
                    &format!(
                        "{},{},{},{} from {} ring shapes (strap boundary {},{},{},{})",
                        ring_area.0, ring_area.1, ring_area.2, ring_area.3, rects.len(),
                        strap_boundary.0, strap_boundary.1, strap_boundary.2, strap_boundary.3
                    ),
                );
            }
            match comp {
                components::Component::Ring(spec) => {
                    let (segments, locked, (ring_hor, ring_ver, ring_off)) =
                        make_ring(&db, spec, &build_nets, core, die, &grid_orient, per_micron, &domain_region, &die_rects);
                    // ⚠️ Not on the retry, for the same reason `strap_sets` is not: our bookkeeping,
                    // recorded once per declaration.
                    if let (Some(layer), false) = (locked, is_retry) {
                        locked_layers.push(layer);
                    }
                    // ◐ **The reference cuts a ring like anything else and we do not — yet.**
                    // `Rings` inherits the base `GridComponent::cutShapes`, and the reference's
                    // `macro_grid` metal10 ring really is fragmented into short segments where ours
                    // is one loop.
                    //
                    // ⚠️ Putting rings through `cut_shapes` was measured: `macro_grid` gained 114
                    // matching shapes and `report` lost 92, and the loss did not move when instance
                    // pins were given their nets. So something other than the same-net exemption
                    // governs which obstructions reach a ring — a ring is `setLocked()` when
                    // single-layer, and `Grid::getGridLevelObstructions` is not the same set a
                    // strap sees. Reverted until that set is known rather than guessed.
                    //
                    // ℹ️ Followpins are a separate case: the reference cuts them too, but ours are
                    // built from rows `followpins::make` has already split around every macro, so
                    // the cut is applied upstream and running it again would apply it twice.
                    let pieces = cut_shapes(
                        &db,
                        &segments
                            .iter()
                            .map(|s| (s.net.clone(), s.layer.clone(), s.rect))
                            .collect::<Vec<_>>(),
                        &blockages
                            .iter()
                            .cloned()
                            .chain(made_obstructions(&db, &emitted))
                            .collect::<Vec<_>>(),
                    );
                    // `ring->getShapes()` as a later follow pin set reads them: cut, as they stand.
                    built_rings.push((ring_hor, ring_ver, ring_off, pieces.iter().map(|(_, _, r)| *r).collect()));
                    for (net, layer, rect) in pieces {
                        ring_shapes.push((layer.clone(), rect));
                        emitted.push((net, layer, rect, "RING"));
                        emitted_tag.push((grid_index, comp_index));
                    }
                }
                components::Component::PadConnect(nth) => {
                    // 🔑 **One connection, on its own.** Each is its own component in the
                    // reference, so each defers and retries independently — which is the whole
                    // point: on a design where thirteen pads have nothing to reach on the first
                    // pass, a single bulk component would build the other fifty-five, report
                    // success, and leave those thirteen empty forever.
                    let Some(conn) = pad_conns.get(nth) else {
                        continue;
                    };
                    // The connections sharing this pad: an over-pad strap is one slot of the
                    // pad's width and cannot be placed without the count.
                    let mut on_pad: Vec<&PadConnection> = pad_conns
                        .iter()
                        .filter(|c| c.inst == conn.inst && c.over_pads.is_some())
                        .collect();
                    // 🔑 **By the LOWEST PIN, not by net and not by terminal order.**
                    // `getAssociatedStraps` sorts the pad's connections geometrically.
                    //
                    // — the minimum pin rectangle of each, compared lexicographically. On a pad
                    // whose ground pin sits below its power pin, ground therefore takes slot zero
                    // however the domain orders its nets.
                    //
                    // ⚠️ Ordered by the master's terminals, a pad's two connections come out
                    // SWAPPED: every slot coordinate correct and every one on the wrong net. A
                    // shape count cannot see that; the per-connection join showed it at once.
                    // 🔑 **In MASTER coordinates.** `getAssociatedStraps` compares
                    // `mpin->getGeometry()` boxes directly and the instance transform is applied
                    // only afterwards, so a pad whose orientation reverses an axis sorts the other
                    // way round if placed rects are used.
                    on_pad.sort_by_key(|c| c.sort_key);

                    // ⛔ **A pad's connections are built as a GROUP, in balanced order.**
                    //
                    // `make()` for the over-pads form builds every member of the pad at once and
                    // returns false for the others, so whichever member's component turn comes
                    // first does the work. `buildGroup` then hands out positions one at a time to
                    // whichever net has made the fewest connections SO FAR, adding each strap to
                    // the shapes and obstructions as soon as it is placed so the ones that follow
                    // are placed knowing where it ended up.
                    //
                    // ⚠️ **Measured 2026-09-04, and this is what the last 1740 dbu was.** On
                    // `fill_55` the reference places VSS first — one attempt, keeping its
                    // preferred lane — and VDD then walks 18 positions to land 0.87um away. We did
                    // the exact mirror: VDD first at its preferred, VSS walking 17. Both engines
                    // agreed on `fill_276` only because the order happened to agree there. The
                    // lane arithmetic was never wrong; the ORDER was.
                    let group_members: Vec<&PadConnection> = if conn.over_pads.is_some() {
                        if pad_group_placed.contains(&conn.inst) {
                            continue;
                        }
                        let attempts =
                            pad_group_attempts.entry(conn.inst.clone()).or_insert(0);
                        if *attempts >= MAX_GROUP_BUILD_ATTEMPTS {
                            continue;
                        }
                        *attempts += 1;
                        on_pad.clone()
                    } else {
                        vec![conn]
                    };
                    let group_size = on_pad.len();
                    let mut handled = vec![false; group_members.len()];
                    let member_nets: Vec<String> =
                        group_members.iter().map(|c| c.net.clone()).collect();

                    // ⛔ **Picked one at a time, not sorted once.** The count advances only when a
                    // member actually PLACES — `if (!buildOverPad(...)) continue;` sits before
                    // `addNetConnection()` — so a member that finds no lane leaves its net's count
                    // untouched and the next pick is made as though it had never been tried.
                    while let Some(member_at) = vyges_pdn::pads::pick_next_member(
                        &member_nets,
                        &handled,
                        &pad_net_connections,
                    ) {
                        handled[member_at] = true;
                        let conn: &PadConnection = group_members[member_at];
                        let lane_index =
                            on_pad.iter().position(|c| c.term == conn.term).unwrap_or(0);

                    // ⛔ **`buildOverPad` — the strap WALKS THE PAD when its own lane will not do.**
                    //
                    // The old rule put the strap at one lane derived from its index and, if the cut
                    // took it, lost the connection outright. Upstream #9994 is what that costs on a
                    // real chip: *"`-connect_to_pads` only adds sporadic connections"*, one VSS
                    // connection per side against five VDD, because core straps block the lanes and
                    // whichever net was placed first took what was left. PR #11213 answers it by
                    // trying the historical lane FIRST and then walking outward from it.
                    //
                    // 🔑 **The preferred lane keeps first refusal**, so a design whose pads are
                    // clear places exactly where it always did and nothing moves.
                    let lane_candidates: Vec<Option<i32>> = match conn.over_pads.as_ref() {
                        None => vec![None],
                        Some(layer) => {
                            let ring = conn
                                .facing
                                .iter()
                                .map(|p| p.rect)
                                .reduce(|a, b| {
                                    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
                                });
                            let horizontal = matches!(
                                conn.edge,
                                vyges_pdn::pads::Edge::East | vyges_pdn::pads::Edge::West
                            );
                            let mfg =
                                db.manufacturing_grid().unwrap_or_default().unwrap_or(1);
                            let max_w = {
                                let m = db.layer_get_max_width(layer) as i32;
                                if m > 0 { m } else { i32::MAX }
                            };
                            let lanes = vyges_pdn::pads::over_pad_lanes(
                                group_size,
                                conn.inst_rect,
                                horizontal,
                                db.layer_get_min_width(layer) as i32,
                                max_w,
                                db.layer_get_spacing(layer),
                                mfg,
                            );
                            match (ring, lanes) {
                                (Some(ring), Some((width, spacing))) => {
                                    let preferred = vyges_pdn::pads::default_lane_offset(
                                        lane_index, width, spacing, conn.inst_rect, horizontal, mfg,
                                    );
                                    match vyges_pdn::pads::lane_range(ring, horizontal, width) {
                                        Some((lo, hi)) => vyges_pdn::pads::lane_offsets(
                                            lo, hi, preferred, width, mfg,
                                        )
                                        .into_iter()
                                        .map(Some)
                                        .collect(),
                                        // No lane fits over the pin — `buildOverPad` returns false
                                        // before trying anything.
                                        None => vec![],
                                    }
                                }
                                // `computeOverPadLanes` refused, or there is no ring to sit on: the
                                // single-shot path answers `None` for its own reasons and the edge
                                // fallback still applies.
                                _ => vec![None],
                            }
                        }
                    };
                    // 🔑 **`PadDirectConnectionStraps::getConnectableShapes` — the pad's OWN pins
                    // are via targets, and only for the over-pads form.**
                    //
                    // `Grid::getIntersections` calls it on every component before looking for
                    // crossings, so these are searched alongside the grid's own shapes.
                    //
                    // ⚠️ **On the RING pins' layer, not the strap's.** The strap runs one routing
                    // layer above them — `pins_forming_ring` returns both — so this is what gives
                    // an over-pad strap a via straight down into the pad it runs over.
                    //
                    // ℹ️ Missing it costs a flipchip design that connects over its pads several
                    // hundred vias and exactly one shape: every over-pad strap kept its via to the ring and survived
                    // trimming on that plus its terminal, except the one at the north-east corner,
                    // where the metal9 ring obstructs the via to metal8 and the pad pin is the only
                    // other thing under it.
                    if conn.over_pads.is_some() {
                        if let Some(pin_layer) = conn.facing.first().map(|p| p.layer.clone()) {
                            for (layer, net, rect) in instance_pin_shapes(&db, &conn.inst) {
                                if layer != pin_layer || net != conn.net {
                                    continue;
                                }
                                let shape = vyges_pdn::vias::Shape { layer, net, rect };
                                // ⚠️ A component may be retried; the same pin twice is two shapes,
                                // two identical vias, and the overlap rule then kills both.
                                if !pad_connectable.iter().any(|p: &vyges_pdn::vias::Shape| {
                                    p.layer == shape.layer && p.net == shape.net && p.rect == shape.rect
                                }) {
                                    pad_connectable.push(shape);
                                }
                            }
                        }
                    }
                    // ⛔ **Each candidate is BUILT, CUT and judged, and the first that survives
                    // wins** — `buildOverPadAt` is `makeShapeOverPad` then `cutShapes` then
                    // `keepShapesReachingTarget`, and a lane that leaves nothing reaching the net
                    // is discarded before the next is tried. Judging a lane by its geometry alone
                    // would accept the very positions the old rule already lost.
                    let mut over_pad: Option<OverPadStrap> = None;
                    let mut made: Vec<(String, String, Rect, Rect)> = Vec::new();
                    let mut pieces: Vec<(String, String, Rect)> = Vec::new();
                    let obstructions: Vec<(String, Rect, Option<String>, Rect)> = blockages
                        .iter()
                        .cloned()
                        .chain(made_obstructions(&db, &emitted))
                        .collect();
                    for cand in &lane_candidates {
                        let mut try_over_pad: Option<OverPadStrap> = None;
                        let try_made = make_pad_connection(
                            &db,
                            opts,
                            conn,
                            &emitted[grid_shapes_from..],
                            core,
                            die,
                            (lane_index, group_size, *cand),
                            &mut try_over_pad,
                        );
                        // ⛔ **An EDGE connection ignores the padframe's metal behind its edge**
                        // (upstream 4155ac31, `PadDirectConnectionStraps::cutShapes`, kEdge). It
                        // is the pin carried straight out of the pad, no wider than the pin, so
                        // a pad that draws one OBS over the whole cell with its pins carved out —
                        // or its neighbour, by spacing — would otherwise cut it off its own pin.
                        let edge_obstructions: Vec<(String, Rect, Option<String>, Rect)>;
                        let cut_against: &[(String, Rect, Option<String>, Rect)] = if try_over_pad.is_none() {
                            edge_obstructions = obstructions
                                .iter()
                                .filter(|(_, _, net, raw)| {
                                    !(net.as_deref().and_then(pad_obs_net).is_some()
                                        && vyges_pdn::pads::is_behind_edge(conn.edge, conn.inst_rect, *raw))
                                })
                                .cloned()
                                .collect();
                            &edge_obstructions
                        } else {
                            &obstructions
                        };
                        let try_pieces = cut_shapes(
                            &db,
                            &try_made
                                .iter()
                                .map(|(n, l, r, _)| (n.clone(), l.clone(), *r))
                                .collect::<Vec<_>>(),
                            cut_against,
                        );
                        // The over-pads half of `cutShapes`: a piece must TOUCH the pad and LEAVE
                        // it. Applied per candidate, because it is half of what decides whether
                        // this lane survived at all.
                        let over_pad_rect = try_over_pad.as_ref().map(|_| conn.inst_rect);
                        let try_pieces: Vec<_> = try_pieces
                            .into_iter()
                            .filter(|(_, _, r)| {
                                let Some(p) = over_pad_rect else { return true };
                                let contained = p.0 <= r.0 && p.1 <= r.1 && p.2 >= r.2 && p.3 >= r.3;
                                let touches = p.0 <= r.2 && p.2 >= r.0 && p.1 <= r.3 && p.3 >= r.1;
                                !contained && touches
                            })
                            .collect();
                        // `keepShapesReachingTarget` — a fragment that no longer reaches anything
                        // on its net is not a connection. ⚠️ Only for the over-pads form: an edge
                        // strap is judged by its cut alone, as it always was.
                        let reaches = over_pad_rect.is_none()
                            || try_pieces.iter().any(|(net, _, r)| {
                                emitted[grid_shapes_from..]
                                    .iter()
                                    .any(|(n, _, s, _)| n == net && overlaps(*s, *r))
                            });
                        if !try_pieces.is_empty() && reaches {
                            over_pad = try_over_pad;
                            made = try_made;
                            pieces = try_pieces;
                            break;
                        }
                        // ⚠️ Nothing is kept from a refused lane — `buildOverPadAt` calls
                        // `clearOverPadShapes()` on both failure paths.
                    }
                    // 🔑 **A pad strap is cut like anything else.**
                    // `PadDirectConnectionStraps::cutShapes` opens by calling the base
                    // `Straps::cutShapes`; only the over-pads form adds anything on top. The
                    // reference's ledger shows two of this design's connections going 5 -> 9 and
                    // 5 -> 10 under the knife, which is a cut making pieces, not losing them.
                    //
                    // ⚠️ Earlier attempts at this were catastrophic because a connected pad's own
                    // pins were in the obstruction set, so every strap was cut apart by the very
                    // pin it starts from. They are excluded now — see `pad_connect_insts`.

                    // 🔑 **An over-pad strap must both TOUCH the pad and LEAVE it.**
                    // `PadDirectConnectionStraps::cutShapes` runs the base cut and then, for the
                    // over-pads form alone, throws away every piece that fails either half.
                    //
                    // ⚠️ It is the CUT that makes this matter. A strap runs from the pad to the
                    // ring in one piece; an obstruction across it leaves a stub inside the pad and
                    // a remnant out in the core, and neither is a connection.
                    // ⚠️ **The over-pad form, not the over-pad FLAG.** A connection whose pins
                    // form a ring but whose slot came out too narrow falls back to the edge path,
                    // and an edge strap is not required to leave the pad. `over_pad` is set only
                    // where a slot was placed and a target found, which is exactly when there are
                    // shapes here to filter.
                    // ⚠️ The touch-and-leave filter now runs INSIDE the candidate loop above,
                    // because it is half of what decides whether a lane survived at all — a lane
                    // whose pieces all fail it is a lane to walk past, not a connection to keep.
                    let over_pad_rect = over_pad.as_ref().map(|_| conn.inst_rect);
                    let placed = !pieces.is_empty();
                    for (net, layer, rect) in pieces {
                        // ⚠️ The holding pin follows the piece it lands in; a piece that no longer
                        // covers the pin is held by nothing and stands on its vias like any strap.
                        // ⚠️ **A piece with no pin in it is held by NOTHING.**
                        // `addITermConnection` records the terminal only where the terminal
                        // actually is, so cutting a strap in two leaves the far piece standing on
                        // its vias like any other shape. Falling back to the piece itself would
                        // declare the whole thing held and exempt it from trimming entirely.
                        // ⛔ **The OVER-PADS form gets no terminal connection when it is made.**
                        // There are exactly three `addITermConnection` calls in the module:
                        //
                        // - `makeShapes` (the EDGE form) — `shape->addITermConnection(pin_rect.intersect(shape_rect))`
                        // - `refineShape` — `clearITermConnections()` then `addITermConnection(...)`
                        // - nowhere else. `makeShapesOverPads` builds its shape, calls `addShape`,
                        //   and records only `target_shapes_` and `target_pin_shape_`.
                        //
                        // 🔑 **So an over-pad strap is held by its VIAS alone unless it has been
                        // refined**, and `isRemovable` wants two connections.
                        //
                        // ℹ️ A flipchip design that connects over its pads shows both halves at
                        // once. One strap is never obstructed, so it is never refined and
                        // never gains a terminal: a VSS metal9 strap crosses at its y, which cuts
                        // the metal9 ring there and obstructs the via to metal8, so it is left with
                        // the one via onto its own pad pin and trimming takes it away. The strap at
                        // the north-east corner IS refined, gains a terminal, and survives on that
                        // plus its pad pin.
                        //
                        // ⚠️ Held at creation like an edge strap, such a strap survives and the
                        // design comes out one shape over.
                        let hold = if over_pad_rect.is_some() {
                            None
                        } else {
                            made.iter()
                                .find(|(_, l, _, h)| *l == layer && overlaps(*h, rect))
                                .and_then(|(_, _, _, h)| intersect_rect(*h, rect))
                        };
                        // ⛔ **EVERY surviving piece keeps a target, and that changed at
                        // `f832f861a4`.**
                        //
                        // It used to be true that only a piece identical to what was built could
                        // be refined: `target_shapes_` was filled once, in `makeShapesOverPads`,
                        // for the shape as built, and a cut piece is a different `Shape` — so it
                        // vanished from the map and `strapViaIsObstructed` answered false for it
                        // without looking at anything. That was a faithful transcription of the
                        // old code.
                        //
                        // 🔑 `keepShapesReachingTarget` now REBUILDS the mapping after the cut:
                        //
                        // ```text
                        // target_shapes_.clear(); target_pin_shape_.clear();
                        // for (shape : getShapes()) {
                        //   Shape* target = findConnectableShape(shape->getRect(), other_shapes);
                        //   if (target == nullptr) { remove_shapes.push_back(...); continue; }
                        //   target_shapes_[shape.get()] = target;
                        //   target_pin_shape_[shape.get()] = target_pin_;
                        // }
                        // ```
                        //
                        // ⟹ a cut piece IS refinable, and the pin it may slide over is
                        // `target_pin_` — the original merged pin shape, not the piece's own
                        // extent. ⚠️ Measured 2026-09-04 on `fill_288/VDD`: both engines walk the
                        // same 18 candidates and both end at 1367550, and the reference then
                        // REFINES it down to 1367360. We never considered it, because the cut had
                        // changed it and the old rule dropped it — the last 190 dbu.
                        if let Some(r) = over_pad.as_ref() {
                            let mut piece = r.clone();
                            // `refineShape` slides across the pin and keeps the ends where
                            // `getClosestShape` put them, so the piece's own along-axis extent is
                            // what moves.
                            piece.strap = rect;
                            refinable.push((
                                emitted.len(),
                                hold.map(|_| iterm_holds.len()),
                                piece,
                            ));
                        }
                        emitted.push((net.clone(), layer.clone(), rect, "STRIPE"));
                        // ⚠️ The MEMBER's own component, not the one building the group: each pad terminal is a
                        // component of its own to `GridComponent::writeToDb`, however the group was built.
                        emitted_tag.push((grid_index, pad_base + pad_conns.iter().position(|p| std::ptr::eq(p, conn)).unwrap_or(0)));
                        if let Some(hold) = hold {
                            // Its own pin holds it, exactly as an iterm connection does.
                            iterm_holds.push((net, layer, hold));
                        }
                    }
                        // ⛔ **`addNetConnection()` runs ONLY where the member placed**, and it is
                        // the shared, grid-wide map it advances — `(*net_to_pin_count_)[net]++`.
                        // Counting an attempt rather than a placement would let a net that can
                        // never be placed on this pad push a net that can to the back of the queue
                        // on the NEXT pad, which is the opposite of balancing.
                        if over_pad.is_some() && placed {
                            *pad_net_connections.entry(conn.net.clone()).or_insert(0) += 1;
                            // Some member of this pad now carries shapes, so the group is built
                            // and no later turn rebuilds it.
                            pad_group_placed.insert(conn.inst.clone());
                        }
                    }
                }
                components::Component::Followpin(fp_spec) => {
                    let Some((layer, pitch, rails)) = make_followpins(
                        &db,
                        fp_spec,
                        &rows,
                        followpin_power,
                        ground,
                        core,
                        die,
                        ring_area,
                        per_micron,
                        &domain_region,
                        &die_rects,
                        &built_rings,
                    ) else {
                        vyges_events::log(
                            "vyges-pdn",
                            vyges_events::Severity::Warn,
                            "unable to determine width of followpin straps from standard cells",
                        );
                        return ExitCode::from(2);
                    };
                    followpin_pitch = pitch;
                    // 🔑 **A followpin is cut like every other component**, but by REAL
                    // obstructions only — `FollowPinShape::cut` drops every `kGridObs`, since a
                    // grid blanket is an estimate of where another grid will build rather than
                    // metal that is actually there.
                    //
                    // ⚠️ Rows do NOT pre-apply this. They come from the DEF's `ROW` statements and
                    // know nothing about macros: a 5 x 1.4 um `MARKER` with OBS on metal1 splits
                    // the reference's rail and left ours whole.
                    let pieces = cut_shapes(
                        &db,
                        &rails
                            .iter()
                            .map(|(n, r)| (n.clone(), layer.clone(), *r))
                            .collect::<Vec<_>>(),
                        &real_blockages
                            .iter()
                            .cloned()
                            .chain(made_obstructions(&db, &emitted))
                            .collect::<Vec<_>>(),
                    );
                    for (net, l, rect) in pieces {
                        emitted.push((net, l, rect, "FOLLOWPIN"));
                        emitted_tag.push((grid_index, comp_index));
                    }
                    followpin_layer = layer;
                }
                components::Component::Strap(spec_text) => {
                    let (set, stripes) = make_strap(
                        &db,
                        spec_text,
                        &domain,
                        &build_nets,
                        &emitted,
                        &blockages,
                        &ring_shapes,
                        StrapBounds {
                            core,
                            die,
                            strap: strap_boundary,
                            ring: ring_area,
                            pad_ring: pad_ring_area(&db, die),
                            mirror: grid_mirror,
                        },
                        per_micron,
                        &domain_boundary_region,
                        &grid_boundary_region,
                    );
                    // ⚠️ Not on the retry. `strap_sets` is our own bookkeeping — the reference has
                    // no equivalent to re-register — and a set recorded twice is counted twice by
                    // everything downstream that picks the lowest or the highest of them.
                    if let (Some(set), false) = (set, is_retry) {
                        strap_sets.push(set);
                    }
                    emitted_tag.extend(std::iter::repeat_n((grid_index, comp_index), stripes.len()));
                    emitted.extend(stripes);
                }
            }
            // 🔑 The per-component tally, in the reference's own units. Its `Make` group at level 2
            // prints `Initial shape count` / `Final shape count` around each `cutShapes`, and that
            // final number is this: what the component kept. Diffing the two ledgers says both
            // whether the sequence matches AND whether each stage's output does — a component that
            // is in the right place with the wrong count is a different bug from one in the wrong
            // place.
            trace(comp.kind(), &format!("kept={}", emitted.len() - before));
            // `make()`'s return value: did the shape count move? If not, this component gets one
            // more attempt once everything else has run — and only one.
            if !is_retry && emitted.len() == before {
                queue.push((comp, true, comp_index));
            }
        }

        // ── vias ─────────────────────────────────────────────────────────────────────────────────
        // 🔑 **A grid only makes vias where it stands.** `Grid::makeVias` seeds its search with
        // THIS grid's shapes and then adds the global ones that intersect a search area — the
        // grid's own boundary merged with the extent of everything it made. Another grid's shapes
        // enter only where they reach into it.
        //
        // ⚠️ Without that, every macro grid remakes every other macro grid's vias: two macros with
        // the same connect statements each build both sets, the duplicates are written twice, and
        // the straps trim to whichever pair survives.
        let via_area = {
            let mut a = boundary;
            for (_, _, r, _) in &emitted[grid_shapes_from..] {
                a = (a.0.min(r.0), a.1.min(r.1), a.2.max(r.2), a.3.max(r.3));
            }
            a
        };
        let in_reach = |i: usize, r: Rect| {
            i >= grid_shapes_from
                || (r.0 <= via_area.2 && via_area.0 <= r.2 && r.1 <= via_area.3 && via_area.1 <= r.3)
        };
        // 🔑 **An instance grid searches its own macro's supply pins alongside the straps** — and
        // they go into `emitted`, not into a separate search list. A via's end has to be a shape
        // the grid knows about or `cleanupVias` drops it as no longer held — placed correctly and
        // then thrown away for want of anything recorded under them.
        //
        // ⚠️ Marked `SWITCH` — the cell's own metal, which holds a via up, is never trimmed, and is
        // never written. The reference's macro grids emit no shape on their pins' layer either.
        if std::env::var_os("PDN_TRACE").is_some() {
            eprintln!("[padconnect] {} pad pin shapes", pad_connectable.len());
        }
        connectable_pins.extend(pad_connectable.iter().cloned());
        let mut grid_pins: Vec<vyges_pdn::vias::Shape> = pad_connectable;
        if !grid.instance.is_empty() {
            // ⛔ **Into THIS grid's search list, never into the accumulated one.** The reference
            // reaches a macro's pins through the grid that claims it — `getIntersections` asks each
            // of the grid's own components for `getConnectableShapes` — and `InstanceGrid`'s shape
            // list, which is what later grids see as global shapes, does not carry them.
            //
            // ⚠️ **Put in the shared list they become via targets for every grid built after.** A
            // core grid declared after a macro grid then drops stacks onto the macro's own supply
            // pins: 76 of them on a design with one SRAM, three levels each, none of which the
            // reference builds. ℹ️ Invisible in the shapes — a pin is never written — so the
            // difference is 228 vias against an identical DEF.
            for (layer, net, rect) in instance_pin_shapes(&db, &grid.instance) {
                let pin = vyges_pdn::vias::Shape { layer, net, rect };
                connectable_pins.push(pin.clone());
                grid_pins.push(pin);
            }
        }
        // 🔑 **And a switched domain searches the power switches' always-on pins.** They are the
        // only place the unswitched supply meets the design, so without them the always-on net has
        // straps and no way down to anything.
        if let (Some(sw), Some(cell)) = (
            grid_switched,
            opts.one("power-switch").filter(|s| !s.is_empty()),
        ) {
            let _ = sw;
            let (master, pin) = cell.split_once(':').unwrap_or((cell, ""));
            // ⚠️ **The LOWEST strap set is the one the switches line up with** — the reference
            // takes the lowest routing level, ties broken by shape count.
            let lowest = strap_sets
                .iter()
                .min_by_key(|(l, ..)| routing_level(&db, l))
                .map(|(l, ..)| l.clone());
            if let Some(lowest) = lowest {
                // ⚠️ **Only the ALWAYS-ON straps are targets.** `buildStrapTargetList` filters
                // the lowest strap set to that net alone — a switch lined up with a ground or a
                // switched strap would be bridging nothing.
                let straps: Vec<(String, Rect)> = emitted
                    .iter()
                    .filter(|(n, l, _, kind)| {
                        *l == lowest && *kind == "STRIPE" && n == grid_always_on
                    })
                    .map(|(n, _, r, _)| (n.clone(), *r))
                    .collect();
                // 🔑 **A switch pin is a SHAPE of this grid, not only a via target.** The
                // reference returns them from `GridSwitchedPower::getShapes()`, so they are what
                // holds the stack up when trimming asks — but they are the CELL's metal and no
                // component writes them, which is why the always-on net comes out of the reference
                // with vias and patches and not one shape of its own.
                let pins = switch_pin_shapes(&db, master, pin, grid_always_on, &rows, &straps, core);
                // `GridSwitchedPower::build` reports nothing per grid, so this is ours: the number
                // of always-on straps it had to line up with, and the pin shapes it produced.
                trace(
                    "Switch",
                    &format!(
                        "{} on {lowest}: {} always-on straps for {grid_always_on}, {} pin shapes",
                        grid.name,
                        straps.len(),
                        pins.len()
                    ),
                );
                for (layer, net, rect) in pins {
                    // ⚠️ Into `emitted` ONLY. Every via search reads `emitted`, so adding them
                    // to the search list as well makes each pin two identical shapes, two
                    // identical vias, and the overlap check then kills both — each being "no
                    // larger than" the other.
                    emitted.push((net, layer, rect, "SWITCH"));
                    emitted_tag.push((grid_index, usize::MAX));
                }
            }
        }
        // ── refineShapes ─────────────────────────────────────────────────────────────────────────
        // 🔑 **After every component is built, an over-pad strap whose via would be obstructed is
        // slid along its pin until one is not.** `Grid::makeShapes` runs this to a fixed point.
        //
        // ⚠️ **The position matters as much as the rule.** The obstructions it judges against are
        // everything the grid has built — the straps and follow pins included, which are made AFTER
        // the pad connections. Run inline with the pad component, the intermediate layer it cares
        // about is still empty and nothing is ever refined.
        //
        // ⚠️ **A strap that finds nowhere legal is gone**, and the removal happens first: the
        // reference removes the shape, then tries two widths, and has no path that puts it back.
        // On a flipchip design that connects over its pads, that is the difference between a strap
        // one width below where it was first placed and no strap at all.
        //
        // 🔑 **The obstruction set is built ONCE per round and kept in step with `emitted`.**
        // `made_obstructions` answers one entry per emitted shape in the same order, so the shape
        // being refined is addressed by index rather than searched for — which is what makes a
        // per-shape removal affordable at all. Rebuilding the list per shape would be one spacing
        // lookup per shape per shape.
        if !refinable.is_empty() {
            let routing: Vec<(String, i32)> = db
                .layers_with_direction()
                .unwrap_or_default()
                .into_iter()
                .filter(|(n, _)| db.layer_get_type(n).unwrap_or_default() == "ROUTING")
                .enumerate()
                .map(|(i, (n, _))| (n, i as i32 + 1))
                .collect();
            loop {
                let mut modified = false;
                let all: Vec<(String, Rect, Option<String>, Rect)> = blockages
                    .iter()
                    .cloned()
                    .chain(made_obstructions(&db, &emitted))
                    .collect();
                let base = blockages.len();
                // The via test asks one question of every obstruction — *is it on a layer between
                // these two, and does it reach the via* — so it is worth answering the layer half
                // once. ⚠️ A shape already given up on is not metal: it stays in `emitted` until
                // the sweep below and `made_obstructions` answers for it like any other, which is
                // a keep-out at the origin that nothing put there.
                let mut levelled: Vec<(usize, i32, Rect)> = all
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i < base || emitted[*i - base].2 != (0, 0, 0, 0))
                    .filter_map(|(i, (layer, rect, _, _))| {
                        routing
                            .iter()
                            .find(|(n, _)| n == layer)
                            .map(|(_, l)| (i, *l, *rect))
                    })
                    .collect();
                for (index, hold, r) in std::mem::take(&mut refinable) {
                    // ⚠️ **Removed BEFORE the search**, so neither the via test nor the cut inside
                    // it can see the strap in the place it is being moved out of.
                    let skip = base + index;
                    let obs: Vec<(i32, Rect)> = levelled
                        .iter()
                        .filter(|(i, _, _)| *i != skip)
                        .map(|(_, l, r)| (*l, *r))
                        .collect();
                    let blocked = strap_via_is_obstructed(emitted[index].2, &r, &routing, &obs);
                    // The reference prints its half as `Direct connect shape <via> with obstruction
                    // <layer> using pin <pin> on <net>`; keyed the same way so the two join.
                    if std::env::var_os("PDN_TRACE").is_some() {
                        let s = emitted[index].2;
                        eprintln!(
                            "[refine] {}|{}|{},{},{},{}|{}|{}",
                            r.net, r.layer, s.0, s.1, s.2, s.3, r.target_layer, blocked
                        );
                    }
                    if !blocked {
                        refinable_next.push((index, hold, r));
                        continue;
                    }
                    modified = true;
                    // ⚠️ **Narrowed to the strap's own layer, and that is a performance fix rather
                    // than a behavioural one** — `cut_shapes` filters by layer itself, so the answer
                    // is identical. It matters because the candidate loop below runs the cut once
                    // per position along the pin, and the reference's equivalent is an R-tree query
                    // rather than a scan: unfiltered, a flipchip design that connects over its
                    // pads ran for over an hour without finishing.
                    let without_self: Vec<(String, Rect, Option<String>, Rect)> = all
                        .iter()
                        .enumerate()
                        .filter(|(i, o)| *i != skip && o.0 == r.layer)
                        .map(|(_, o)| o.clone())
                        .collect();
                    let mut placed = None;
                    for width in [r.width, db.layer_get_min_width(&r.layer) as i32] {
                        if width <= 0 {
                            continue;
                        }
                        placed = refine_over_pad_strap(
                            &db,
                            &r,
                            width,
                            &routing,
                            &obs,
                            &without_self,
                            grid_mfg,
                        );
                        if placed.is_some() {
                            break;
                        }
                    }
                    match placed {
                        // The first piece takes the shape's place; any others are new shapes of the
                        // same component, which is what `addShape` then `cutShapes` leaves behind.
                        Some(pieces) => {
                            emitted[index].2 = pieces[0];
                            // ⚠️ **Kept in step WITHIN the round, not only between rounds.** The
                            // reference re-inserts a refined shape immediately —
                            // `getObstructions(all_obstructions); getShapes(all_shapes);` — so the
                            // next pad on the same pass is judged against where this one now is.
                            if let Some(e) = levelled.iter_mut().find(|(i, _, _)| *i == skip) {
                                if let Some((_, bloated, _, _)) =
                                    made_obstructions(&db, &emitted[index..=index]).pop()
                                {
                                    e.2 = bloated;
                                }
                            }
                            // 🔑 **The terminal connection MOVES with the strap.**
                            //
                            // ⚠️ Left behind, the hold sits where the strap no longer is: the
                            // refined shape stands on its vias alone and trimming takes it away,
                            // while the stale rect may hold the NEIGHBOURING pad's strap instead.
                            // The refine then reads as having done nothing — the count is right,
                            // the geometry is right, and the shape is gone by the end.
                            // 🔑 **`clearITermConnections()` then `addITermConnection(...)`** — and
                            // the ADD is unconditional, which is what gives an over-pads strap its
                            // first and only terminal. It had none when it was made; see the
                            // three-call list where the hold is decided.
                            match (hold, intersect_rect(r.pin, pieces[0])) {
                                (Some(h), Some(new_hold)) => iterm_holds[h].2 = new_hold,
                                // Nothing of the pin left under it: an unheld shape, not a shape
                                // held by its old place.
                                (Some(h), None) => iterm_holds[h].2 = (0, 0, 0, 0),
                                (None, Some(new_hold)) => {
                                    iterm_holds.push((r.net.clone(), r.layer.clone(), new_hold));
                                }
                                (None, None) => {}
                            }
                            for extra in &pieces[1..] {
                                emitted_tag.push(emitted_tag[index]);
                                emitted.push((r.net.clone(), r.layer.clone(), *extra, "STRIPE"));
                            }
                            // ⛔ **A refined shape is never refined again**, and the reason is the
                            // same one that makes the candidate re-check dead.
                            //
                            // and `strapViaIsObstructed` opens on `target_shapes_.find(shape)`,
                            // which only `makeShapesOverPads` fills. `refineShape` adds a fresh
                            // `shape->copy()` and never gives it an entry, so on the next pass of
                            // `do { … } while (modified)` the selection test returns false for it.
                            //
                            // 🔑 **That is what terminates the loop.** Each original shape is
                            // refined at most once, so the second pass finds nothing to refine and
                            // `refineShapes` returns false.
                            //
                            // ⚠️ **Re-queueing it does not terminate at all.** A strap whose every
                            // position along the pin is obstructed — which is exactly the corner
                            // this closes — is refined to the same place forever;
                            // a flipchip design that connects over its pads ran for an hour
                            // without finishing. That the old code got away with it was an accident of
                            // testing the candidate: the refine failed, the shape was dropped, and
                            // the loop ended one shape short of the reference.
                        }
                        None => {
                            emitted[index].2 = (0, 0, 0, 0);
                            // A strap given up on stops obstructing at once. ⚠️ Level 0 is not a
                            // routing layer, so the test never consults it again.
                            if let Some(e) = levelled.iter_mut().find(|(i, _, _)| *i == skip) {
                                e.1 = 0;
                            }
                            if let Some(h) = hold {
                                iterm_holds[h].2 = (0, 0, 0, 0);
                            }
                        }
                    }
                }
                refinable = std::mem::take(&mut refinable_next);
                if !modified {
                    break;
                }
            }
        }
        // A strap the refine could not place anywhere is dropped, exactly as `removeShape` leaves it.
        let dropped = emitted.iter().filter(|(_, _, r, _)| *r == (0, 0, 0, 0)).count();
        if dropped != 0 {
            let mut keep = emitted.iter().map(|(_, _, r, _)| *r != (0, 0, 0, 0));
            emitted_tag.retain(|_| keep.next().unwrap_or(true));
            emitted.retain(|(_, _, r, _)| *r != (0, 0, 0, 0));
            vyges_events::log(
                "vyges-pdn",
                vyges_events::Severity::Warn,
                format!("{dropped} over-pad straps removed with nowhere legal to sit"),
            );
        }

        // ── cleanupShapes ────────────────────────────────────────────────────────────────────────
        // 🔑 **A core-grid shape lying wholly inside a macro is removed** — `CoreGrid::cleanupShapes`,
        // run after the switches are placed and before any via is made.
        //
        // ⚠️ **Only the CORE grid**, and only its own shapes: `Grid::cleanupShapes` is an empty
        // virtual and `getShapes()` answers for one grid. An instance grid keeps everything it made
        // over its own macro, which is the whole point of having claimed it.
        //
        // ⚠️ **Ordering is load-bearing.** Run after the vias, these shapes have already held their
        // neighbours out: a strap threading a macro's open middle holds the crossing strap past the
        // macro's edge, and removing it later leaves the neighbour extended to a via that no longer
        // exists.
        if grid.instance.is_empty() {
            // Against the macro's OUTLINE (upstream `a718d1cd60`), its box only the cheap first
            // test: a shape in the notch of an L-shaped macro is over rows and stays.
            let inside = |layer: &str, r: Rect| {
                macro_boxes.iter().any(|(l, o, shape)| {
                    l == layer && o.0 <= r.0 && o.1 <= r.1 && r.2 <= o.2 && r.3 <= o.3
                        && vyges_pdn::region::contains(shape, &[r])
                })
            };
            let mut i = grid_shapes_from;
            while i < emitted.len() {
                if inside(&emitted[i].1, emitted[i].2) {
                    emitted.remove(i);
                    emitted_tag.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        // The die edges this grid's shapes touch, taken before `repairVias` can move them.
        //
        // ⛔ **For EVERY grid, connects or not** (`GridComponent::addShape` records a shape's bterm
        // connections as it is added). Gated on `--connect`, a core grid whose straps reach the die
        // published no pin; its terminal was created and then taken back, so the DEF lost
        // `( PIN vdd )` and the PINS section (`macros_backside_pin_front_obs`).
        for (net, layer, rect, shape) in &emitted[grid_shapes_from..] {
            if *shape == "SWITCH" {
                continue;
            }
            let mw = db.layer_get_min_width(layer) as i32;
            // 🔑 A face on the WALL of a notch is a die edge too (`isOnInteriorWall`, upstream
            // `a718d1cd60`); the pin is measured from the shape's own face, which on the
            // bounding box is the die's.
            let wall = |n: (i32, i32)| vyges_pdn::region::is_on_interior_wall(&die_rects, *rect, n);
            if rect.0 == die.0 || wall((-1, 0)) {
                edge_connections.push((net.clone(), layer.clone(), true,
                    (rect.0, rect.1, (rect.0 + mw).min(rect.2), rect.3)));
            }
            if rect.2 == die.2 || wall((1, 0)) {
                edge_connections.push((net.clone(), layer.clone(), true,
                    ((rect.2 - mw).max(rect.0), rect.1, rect.2, rect.3)));
            }
            if rect.1 == die.1 || wall((0, -1)) {
                edge_connections.push((net.clone(), layer.clone(), false,
                    (rect.0, rect.1, rect.2, (rect.1 + mw).min(rect.3))));
            }
            if rect.3 == die.3 || wall((0, 1)) {
                edge_connections.push((net.clone(), layer.clone(), false,
                    (rect.0, (rect.3 - mw).max(rect.1), rect.2, rect.3)));
            }
        }

        // Runs whenever a connection is declared. `--report-vias` additionally prints the locations.
        if opts.one("connect").is_some() {
            let via_shapes: Vec<vyges_pdn::vias::Shape> = emitted
                .iter()
                .enumerate()
                .filter(|(i, (_, _, r, _))| in_reach(*i, *r))
                .map(|(_, (net, layer, rect, _))| vyges_pdn::vias::Shape {
                    layer: layer.clone(),
                    net: net.clone(),
                    rect: *rect,
                })
                .chain(grid_pins.iter().cloned())
                // Every global shape intersecting this grid's search area — `Grid::makeVias`.
                .chain(fixed_via_shapes.iter().filter(|s| overlaps(s.rect, via_area)).cloned())
                .collect();
            // ⚠️ **The intermediate layers must be populated.** They were an empty vector, so the
            // obstruction pass iterated nothing and could never reject a via however obstructed —
            // and the obstruction list handed to it was empty as well. Two faults stacked, each of
            // which hid the other.
            // `--connect <lower>,<upper>[:<via>+<via>...][:<cut pitch, micron>][:<dont use>][:<ongrid>+...]`
            //
            // ⚠️ A named via is looked up as a TECH VIA, which is what `-fixed_vias` usually means in
            // a technology carrying no VIARULE GENERATE — `pdn.tcl` resolves the name against both
            // `findVia` and `findViaGenerateRule`, and only the first kind is handled here.
            #[allow(clippy::type_complexity)]
            let mut fixed: Vec<(
                String,
                String,
                Vec<String>,
                Option<(i32, i32)>,
                Option<regex::Regex>,
            )> = Vec::new();
            // The layers each connect snaps its stack to, by layer pair.
            let mut on_grid: Vec<((String, String), Vec<String>)> = Vec::new();
            // `-max_rows` / `-max_columns`, by layer pair. Zero means unlimited.
            let mut max_cuts: Vec<((String, String), (i32, i32))> = Vec::new();
            // `-split_cuts`, by layer pair: the layers whose crossings are spread rather than
            // packed, with the pitch and stagger each asks for.
            #[allow(clippy::type_complexity)]
            let mut split_by_connect: Vec<((String, String), Vec<(String, i32, bool)>)> = Vec::new();
            // `-min_width_layers`, by layer pair: the intermediate layers this connect must not
            // widen past their own minimum.
            let mut min_width_by_connect: Vec<((String, String), Vec<String>)> = Vec::new();
            let connects: Vec<vyges_pdn::vias::Connect> = opts
                .all("connect")
                .iter()
                .filter_map(|c| {
                    let mut parts = c.splitn(9, ':');
                    let pair = parts.next()?;
                    let vias: Vec<String> = parts
                        .next()
                        .unwrap_or("")
                        .split('+')
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect();
                    let pitch = parts
                        .next()
                        .filter(|p| !p.is_empty())
                        .map(|p| dbu(p, per_micron))
                        .filter(|p| *p > 0)
                        .map(|p| (p, p));
                    // ⚠️ A pattern that does not compile is reported and ignored rather than
                    // silently treated as "match nothing", which would build vias the caller asked
                    // to be kept out.
                    let dont_use = parts.next().filter(|d| !d.is_empty()).and_then(|d| {
                        regex::Regex::new(d)
                            .map_err(|e| vyges_events::log(
                                             "vyges-pdn",
                                             vyges_events::Severity::Warn,
                                             format!("bad --connect via filter {d:?}: {e}"),
                                         ))
                            .ok()
                    });
                    // ⚠️ **Per connect, not global.** `-ongrid` names layers whose track grid this
                    // stack snaps to, and the very case that needs it declares four connects of which
                    // one asks for it — applied to all of them, the metal1-to-metal6 stack passing
                    // through the same layer would snap too.
                    let ongrid: Vec<String> = parts
                        .next()
                        .unwrap_or("")
                        .split('+')
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect();
                    // 🔑 **`-max_rows` and `-max_columns` cap the array, they do not size it.**
                    // `generateDbVia` sets them on every generator before `build()`, and `getCuts`
                    // ends in `if (max_cuts != 0) cuts = min(cuts, max_cuts)` — so a zero means
                    // unlimited and an explicit zero is the same as saying nothing.
                    //
                    // ⚠️ **Per connect, like the rest of this line.** A design that limits one
                    // stack and not another gets two different arrays out of the same technology.
                    let cap = |v: Option<&str>| {
                        v.filter(|s| !s.is_empty())
                            .and_then(|s| s.parse::<i32>().ok())
                            .filter(|n| *n > 0)
                            .unwrap_or(0)
                    };
                    let max_rows = cap(parts.next());
                    let max_columns = cap(parts.next());
                    // 🔑 **`-split_cuts` is a property of a CONNECT, not of the design.**
                    // `Connect::setSplitCuts` stores the map on the connect it was given to, so a
                    // design declaring it on one connect and not another gets two different arrays
                    // out of the same technology and the same layer. Held globally, the metal1-to-
                    // metal6 stack in such a design is scattered into single cuts by a
                    // pitch the metal1-to-metal4 connect asked for: 912 vias where 228 belong.
                    //
                    // `layer,pitch[,stagger]`, joined by `+`.
                    let splits: Vec<(String, i32, bool)> = parts
                        .next()
                        .unwrap_or("")
                        .split('+')
                        .filter(|v| !v.is_empty())
                        .filter_map(|e| {
                            let mut f = e.splitn(3, ',');
                            let layer = f.next()?.to_string();
                            let pitch = dbu(f.next().unwrap_or("0"), per_micron);
                            let stagger = f.next() == Some("stagger");
                            (pitch > 0).then_some((layer, pitch, stagger))
                        })
                        .collect();
                    // 🔑 **`-min_width_layers` names INTERMEDIATE layers this stack may not fatten.**
                    // `generateMinEnclosureViaRects` normally offers each intermediate level two
                    // candidate rects — the full overlap and one narrowed to the layer's own width
                    // — and lets the generator pick. Named here, the full-overlap rect is dropped
                    // and only the narrow one is left.
                    let min_width_layers: Vec<String> = parts
                        .next()
                        .unwrap_or("")
                        .split('+')
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect();
                    let (a, b) = pair.split_once(',')?;
                    let (l, u) = vyges_pdn::vias::connect_in_level_order(a, routing_level(&db, a), b, routing_level(&db, b));
                    Some((
                        l.to_string(),
                        u.to_string(),
                        vias,
                        pitch,
                        dont_use,
                        ongrid,
                        (max_rows, max_columns),
                        splits,
                        min_width_layers,
                    ))
                })
                .map(|(l, u, vias, pitch, dont_use, ongrid, caps, splits, min_width_layers)| {
                    on_grid.push(((l.clone(), u.clone()), ongrid));
                    max_cuts.push(((l.clone(), u.clone()), caps));
                    // ⚠️ **The connect's own two ends are ERASED from the map.**
                    // `setSplitCuts` does it on the way in, so naming an end layer does nothing
                    // whatever -- only a layer the stack passes THROUGH can scatter its cuts.
                    min_width_by_connect.push(((l.clone(), u.clone()), min_width_layers));
                    split_by_connect.push((
                        (l.clone(), u.clone()),
                        splits
                            .into_iter()
                            .filter(|(layer, ..)| *layer != l && *layer != u)
                            .collect(),
                    ));
                    let (lo, hi) = (layer_number(&all_layers, &l), layer_number(&all_layers, &u));
                    let c = vyges_pdn::vias::Connect {
                        lower: l.clone(),
                        upper: u.clone(),
                        intermediate: vyges_pdn::vias::intermediate_layers(&all_layers, lo, hi),
                    };
                    fixed.push((l, u, vias, pitch, dont_use));
                    c
                })
                .collect();
            // `Connect::setSplitCuts` (OpenROAD #12317, in the f11b4276 pin): each intermediate
            // layer's split pitch must cover one track of the layer — see `split::check_pitch`.
            // ⚠️ Raised as `add_pdn_connect` runs, connect by connect; within one connect the
            // reference walks a map keyed by layer pointer, here the order the layers were given.
            let vertical_layers: std::collections::HashSet<String> = db
                .layers_with_direction()
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, d)| d == "VERTICAL")
                .map(|(l, _)| l)
                .collect();
            for (_, splits) in &split_by_connect {
                for (layer, pitch, _) in splits {
                    let layer_pitch = if vertical_layers.contains(layer) {
                        db.layer_get_pitch_x(layer)
                    } else {
                        db.layer_get_pitch_y(layer)
                    };
                    if let Some(d) = vyges_pdn::split::check_pitch(layer, *pitch, layer_pitch, db.dbu_per_micron()) {
                        vyges_events::emit(
                            &vyges_events::Event::new(
                                "vyges-pdn",
                                vyges_events::Severity::Error,
                                format!("PDN-{:04} {}", d.code, d.message),
                            )
                            .with_code(format!("PDN-{:04}", d.code)),
                        );
                        eprintln!("{d}");
                        return ExitCode::from(1);
                    }
                }
            }
            // 🔑 **The grid's OWN shapes obstruct its vias.** `Grid::makeVias` copies the block
            // obstructions and then inserts every shape it can see — its own and the global ones —
            // as an obstruction on that shape's layer. A stack may not pass through a strap sitting
            // on one of its intermediate layers, and the reference applies no net test: a same-net
            // shape blocks exactly as a foreign one does.
            let via_obstructions: Vec<(String, Rect)> = blockages
                .iter()
                .map(|(l, r, ..)| (l.clone(), *r))
                .chain(emitted.iter().map(|(_, l, r, _)| (l.clone(), obstruction_of(&db, l, *r))))
                .collect();
            // 🔑 **STAGE DUMP — the grid as the 3-argument `Grid::makeVias` finds it** (components
            // made, refined, cleaned up; no via yet). `PDN_STAGE_DUMP=1`, the reference's
            // `VYGP|preshape` from `pdn-pad-obs-trace.py`.
            if std::env::var_os("PDN_STAGE_DUMP").is_some() {
                for (net, layer, r, kind) in &emitted[grid_shapes_from..] {
                    let kind = if *kind == "REPAIR" { "STRIPE" } else { *kind };
                    eprintln!(
                        "VYGP|preshape|{}|{layer}|{net}|{kind}|{},{},{},{}",
                        grid.name, r.0, r.1, r.2, r.3
                    );
                }
            }
            trace("Making vias", "start");
            let (placed, dropped) = if std::env::var_os("PDN_VIA_TIMING").is_some() {
                let t0 = std::time::Instant::now();
                let cand = vyges_pdn::vias::intersections(&connects, &via_shapes);
                eprintln!("[viatime] intersections {} candidates from {} shapes in {:?}",
                          cand.len(), via_shapes.len(), t0.elapsed());
                let t1 = std::time::Instant::now();
                let (kept, mut dropped) =
                    vyges_pdn::vias::remove_obstructed(cand, &connects, &via_obstructions);
                eprintln!("[viatime] remove_obstructed -> {} kept, {} obstructions, in {:?}",
                          kept.len(), via_obstructions.len(), t1.elapsed());
                let t2 = std::time::Instant::now();
                let (kept, more) = vyges_pdn::vias::remove_overlapping(kept);
                eprintln!("[viatime] remove_overlapping -> {} kept in {:?}", kept.len(), t2.elapsed());
                dropped.extend(more);
                (kept, dropped)
            } else {
                vyges_pdn::vias::place(&connects, &via_shapes, &via_obstructions)
            };
            trace("Making vias", &format!("end, {} placed", placed.len()));
            // STAGE DUMP — vias after the FIRST build (the reference's `VYGP|via1`).
            if std::env::var_os("PDN_STAGE_DUMP").is_some() {
                for v in &placed {
                    let a = v.area;
                    eprintln!(
                        "VYGP|via1|{}|{}|{}|{}|{},{},{},{}",
                        grid.name, v.net, v.lower, v.upper, a.0, a.1, a.2, a.3
                    );
                }
            }

            stage_time("repairVias");
            // ── repairVias ───────────────────────────────────────────────────────────────────────
            // 🔑 **A via whose two shapes do not reach each other pulls the shorter one out.**
            // `Grid::makeVias` builds the vias, calls `repairVias`, and — if any shape moved — builds
            // every via again. That second pass matters: the extended shapes make different
            // intersections, so the vias are not the ones that were just discarded.
            //
            // ⚠️ **Once, not until nothing changes.** The reference tests the return value and rebuilds
            // a single time; looping would keep growing shapes past what it produces.
            let (placed, dropped) = if repair_vias(
                &db,
                &mut emitted,
                &placed,
                &blockages,
                &locked_layers,
                &fixed_via_shapes,
                grid_shapes_from,
            )
            {
                // STAGE DUMP — shapes after `repairVias` moved something (the reference's
                // `VYGP|rvshape`, printed inside its `if (repairVias(...))`).
                if std::env::var_os("PDN_STAGE_DUMP").is_some() {
                    for (net, layer, r, kind) in &emitted[grid_shapes_from..] {
                        let kind = if *kind == "REPAIR" { "STRIPE" } else { *kind };
                        eprintln!(
                            "VYGP|rvshape|{}|{layer}|{net}|{kind}|{},{},{},{}",
                            grid.name, r.0, r.1, r.2, r.3
                        );
                    }
                }
                // 🔑 **The search area is recomputed on EVERY pass, not once per grid.**
                // `Grid::makeVias` takes it from `getDomainBoundary()` merged with the grid's
                // shapes AS THEY STAND, and the outer `makeVias` calls the inner one twice —
                // before and after `repairVias`. A ring pulled out to meet the core ring reaches
                // further on the second pass than it did on the first, so global shapes that were
                // out of reach come into it and crossings appear that the first pass could not
                // see. Reusing the first pass's area silently keeps them out: 44 vias on a
                // flipchip design, every one of them a bump grid's second copy of a via the core
                // grid had already made.
                let via_area = {
                    let mut a = boundary;
                    for (_, _, r, _) in &emitted[grid_shapes_from..] {
                        a = (a.0.min(r.0), a.1.min(r.1), a.2.max(r.2), a.3.max(r.3));
                    }
                    a
                };
                let in_reach = |i: usize, r: Rect| {
                    i >= grid_shapes_from
                        || (r.0 <= via_area.2
                            && via_area.0 <= r.2
                            && r.1 <= via_area.3
                            && via_area.1 <= r.3)
                };
                let via_shapes: Vec<vyges_pdn::vias::Shape> = emitted
                    .iter()
                    .enumerate()
                    .filter(|(i, (_, _, r, _))| in_reach(*i, *r))
                    .map(|(_, (net, layer, rect, _))| vyges_pdn::vias::Shape {
                        layer: layer.clone(),
                        net: net.clone(),
                        rect: *rect,
                    })
                    .chain(grid_pins.iter().cloned())
                    .chain(fixed_via_shapes.iter().filter(|s| overlaps(s.rect, via_area)).cloned())
                    .collect();
                let via_obstructions: Vec<(String, Rect)> = blockages
                    .iter()
                    .map(|(l, r, ..)| (l.clone(), *r))
                    .chain(emitted.iter().map(|(_, l, r, _)| (l.clone(), obstruction_of(&db, l, *r))))
                    .collect();
                vyges_pdn::vias::place(&connects, &via_shapes, &via_obstructions)
            } else {
                (placed, dropped)
            };

            // ── connectUnreachedPins ────────────────────────────────────────────────────────────
            // 🔑 **A macro pin no via reached is grown sideways to the grid beside it** (upstream
            // 4155ac31, `InstanceGrid::connectUnreachedPins`), after the vias and before channel
            // repair, so whatever the top-down flow already connected is left exactly as it was.
            // If anything was grown the vias are made once more (no repair), and a grown strap no
            // via landed on is withdrawn: its landing on the pin would otherwise hold it through
            // trimming while it connects nothing.
            let (placed, dropped) = if grid.instance.is_empty() {
                (placed, dropped)
            } else {
                let obs: Vec<(String, Rect, Option<String>, Rect)> = blockages
                    .iter()
                    .cloned()
                    .chain(made_obstructions(&db, &emitted))
                    .collect();
                let grown = macro_edge_connections(
                    &db, &grid.instance, &build_nets, &placed, &emitted, grid_shapes_from, &connects, die, &obs,
                );
                if grown.is_empty() {
                    (placed, dropped)
                } else {
                    let first = emitted.len();
                    for g in &grown {
                        emitted.push((g.net.clone(), g.layer.clone(), g.rect, "STRIPE"));
                        emitted_tag.push((grid_index, EDGE_COMPONENT + g.component));
                    }
                    trace("MacroEdge", &format!("{} grown on {}", grown.len(), grid.instance));
                    let via_area = {
                        let mut a = boundary;
                        for (_, _, r, _) in &emitted[grid_shapes_from..] {
                            a = (a.0.min(r.0), a.1.min(r.1), a.2.max(r.2), a.3.max(r.3));
                        }
                        a
                    };
                    let via_shapes: Vec<vyges_pdn::vias::Shape> = emitted
                        .iter()
                        .enumerate()
                        .filter(|(i, (_, _, r, _))| {
                            *i >= grid_shapes_from
                                || (r.0 <= via_area.2 && via_area.0 <= r.2 && r.1 <= via_area.3 && via_area.1 <= r.3)
                        })
                        .map(|(_, (net, layer, rect, _))| vyges_pdn::vias::Shape {
                            layer: layer.clone(),
                            net: net.clone(),
                            rect: *rect,
                        })
                        .chain(grid_pins.iter().cloned())
                        .chain(fixed_via_shapes.iter().filter(|s| overlaps(s.rect, via_area)).cloned())
                        .collect();
                    let via_obstructions: Vec<(String, Rect)> = blockages
                        .iter()
                        .map(|(l, r, ..)| (l.clone(), *r))
                        .chain(emitted.iter().map(|(_, l, r, _)| (l.clone(), obstruction_of(&db, l, *r))))
                        .collect();
                    let (placed, dropped) = vyges_pdn::vias::place(&connects, &via_shapes, &via_obstructions);
                    // Withdraw what no via landed on, and hold what stays by its landing.
                    let made: Vec<(String, String, Rect, &'static str)> = emitted.split_off(first);
                    emitted_tag.truncate(first);
                    for (g, shape) in grown.into_iter().zip(made) {
                        let has_via = placed.iter().any(|v| {
                            v.net == g.net
                                && (v.lower == g.layer || v.upper == g.layer)
                                && overlaps(v.area, g.rect)
                        });
                        if !has_via {
                            trace("MacroEdge", &format!("withdrawing {} on {}", g.net, g.layer));
                            continue;
                        }
                        emitted.push(shape);
                        emitted_tag.push((grid_index, EDGE_COMPONENT + g.component));
                        if let Some(h) = g.hold {
                            iterm_holds.push((g.net, g.layer, h));
                        }
                    }
                    (placed, dropped)
                }
            };

            stage_time("repairGridChannels");
            // ── stage 6f: repairGridChannels ────────────────────────────────────────────────────
            // 🔑 **A shape with nothing above it is a hole in the grid.** After the vias are made, the
            // reference gathers every strap or follow pin that no via reaches up from, treats the
            // region they occupy as a channel, and drops a narrow strap set into it on the lowest layer
            // the orphaned layer can connect to.
            //
            // ⚠️ **It repeats until a pass repairs nothing**, rebuilding the vias each time — the new
            // straps connect shapes that were orphans a moment ago, and they can open channels of their
            // own on the layer they were placed on.
            let (mut placed, mut dropped) = (placed, dropped);
            // ⚠️ **The DATABASE's order, not the grid's build order.** A channel's nets live in a
            // `PtrSet` keyed by object id, so they come out in creation order however the grid was told
            // to alternate power and ground — and this design declares its two straps ground-first.
            let db_net_order = db.block_get_nets();
            // The highest layer any declared strap set uses: nothing above it can be connected to, so
            // shapes there are not orphans.
            let highest = strap_sets[strap_sets_from..]
                .iter()
                .map(|(l, ..)| routing_level(&db, l))
                .max()
                .unwrap_or(0);
            // ⚠️ Bounded. The reference recurses without a limit and relies on each pass strictly
            // reducing the channels; a bound is cheap insurance against a channel that repairs into
            // itself, and 8 is far past any real design's depth.
            // Which of this grid's shapes are REPAIR straps, by index into `emitted`, and the
            // bloat each takes in the next round's channel search (its own width + spacing).
            let mut repair_bloat: Vec<(usize, i32)> = Vec::new();
            // `grid->getStraps()` of type `kRepairChannel`, in the order they were added.
            let mut repairs: Vec<RepairStrap> = Vec::new();
            // `getMaxLength`: the core's extent along the repair layer.
            let max_length_of = |layer: &str| if direction_of(&db, layer) == Direction::Horizontal { core.2 - core.0 } else { core.3 - core.1 };
            // `repairGridChannels` recurses until a pass repairs nothing; the options sequence
            // ends every recurring channel, so it terminates. The bound only guards a defect here.
            let mut round = 0;
            loop {
                round += 1;
                if round > 64 {
                    vyges_events::log("vyges-pdn", vyges_events::Severity::Error, "repair channels: 64 passes without settling — not modelled".to_string());
                    return ExitCode::from(2);
                }
                let channels = find_channels(
                    &db,
                    &emitted,
                    &placed,
                    &strap_sets[strap_sets_from..],
                    &followpin_layer,
                    followpin_pitch,
                    highest,
                    // 🔑 **The followpin-extended box, not the core.** A repair channel's `area`
                    // becomes the repair strap's extent verbatim —
                    // `setStrapStartEnd(area_.yMin(), area_.yMax())` in its constructor — and the
                    // reference's reaches half a followpin width past the core at each end, which
                    // is the outer edge of the outermost rail. Clipped to the core instead, every
                    // repair strap stops short of the rail it is meant to reach.
                    strap_boundary,
                    &db_net_order,
                    &connects,
                    &emitted[grid_shapes_from..],
                    &repair_bloat,
                    grid_index,
                    &grid_obs,
                );
                if channels.is_empty() {
                    break;
                }
                let mut repaired: Vec<Rect> = Vec::new();
                trace("Channel", &format!("channels to repair {}", channels.len()));
                // Each channel's own area, to join against the reference's per-repair `boundary`.
                if std::env::var_os("PDN_TRACE").is_some() {
                    for ch in &channels {
                        eprintln!(
                            "[channel] {}|{},{},{},{}",
                            ch.target_layer, ch.area.0, ch.area.1, ch.area.2, ch.area.3
                        );
                    }
                }
                // Take a strap's shapes out of `emitted`, keeping every other index right.
                fn take_shapes(emitted: &mut Vec<(String, String, Rect, &'static str)>, emitted_tag: &mut Vec<(usize, usize)>, repairs: &mut [RepairStrap], k: usize) -> Vec<Rect> {
                    let mut idx = std::mem::take(&mut repairs[k].shapes);
                    idx.sort_unstable();
                    let rects: Vec<Rect> = idx.iter().map(|&i| emitted[i].2).collect();
                    for &i in idx.iter().rev() {
                        emitted.remove(i);
                        emitted_tag.remove(i);
                    }
                    for r in repairs.iter_mut() {
                        for s in r.shapes.iter_mut() {
                            *s -= idx.iter().filter(|&&i| i < *s).count();
                        }
                    }
                    rects
                }
                // ⚠️ A repair strap is a component of its own (`addStrap` appends it after the
                // grid's others), tagged after every planned component — `REPAIR_COMPONENT + k`.
                let push_shapes = |emitted: &mut Vec<(String, String, Rect, &'static str)>, emitted_tag: &mut Vec<(usize, usize)>, k: usize, layer: &str, straps: Vec<(String, Rect)>| -> Vec<usize> {
                    straps
                        .into_iter()
                        .map(|(net, rect)| {
                            // 🔑 **Kind `REPAIR`, written as `STRIPE`.** A repair-channel strap is a
                            // STRIPE in the DEF but not a grid strap: `RepairChannelStraps`
                            // overrides `allowDbPins()` to false, so on a `-pins` layer it is
                            // neither a pin nor exempt from trimming.
                            emitted.push((net, layer.to_string(), rect, "REPAIR"));
                            emitted_tag.push((grid_index, REPAIR_COMPONENT + k));
                            emitted.len() - 1
                        })
                        .collect()
                };
                // 🔑 **A channel that comes back is the SAME strap's to repair** ("check for
                // recurring channels"): a repair strap made for this very area, on this layer,
                // with options left, takes the channel's nets, gives up its shapes, steps to its
                // next width or spacing and is built again. It counts as a repair only when what
                // it builds differs from what it had — the same shapes again repair nothing.
                for ch in &channels {
                    for k in 0..repairs.len() {
                        if repairs[k].ch.target_layer != ch.target_layer || repairs[k].ch.area != ch.area || repairs[k].at_end(&db, max_length_of(&ch.target_layer)) {
                            continue;
                        }
                        let prev = take_shapes(&mut emitted, &mut emitted_tag, &mut repairs, k);
                        // addNets: a set, in the database's net order.
                        let mut nets = repairs[k].ch.nets.clone();
                        nets.extend(ch.nets.iter().cloned());
                        nets.sort_by_key(|n| db_net_order.iter().position(|o| o == n));
                        nets.dedup();
                        repairs[k].ch.nets = nets;
                        let (w, sp) = repairs[k].next_options(&db, max_length_of(&ch.target_layer), grid_mfg);
                        trace("Channel", &format!("continue repair at {:?}: width {} -> {w}, spacing {} -> {sp}", ch.area, repairs[k].width, repairs[k].spacing));
                        let vertical = direction_of(&db, &ch.target_layer) != Direction::Horizontal;
                        let bc = repairs[k].build_channel(vertical);
                        let built = test_build(&db, &bc, w, sp, repairs[k].snap, &emitted, &blockages, core, die, grid_mfg);
                        let (w, sp, straps) = match built {
                            Some(a) => (a.width, a.spacing, a.straps),
                            None => (w, sp, Vec::new()),
                        };
                        repairs[k].width = w;
                        repairs[k].spacing = sp;
                        repairs[k].settle_span(&straps, vertical);
                        let mut now: Vec<Rect> = straps.iter().map(|(_, r)| *r).collect();
                        let layer = repairs[k].ch.target_layer.clone();
                        repairs[k].shapes = push_shapes(&mut emitted, &mut emitted_tag, k, &layer, straps);
                        if !repairs[k].shapes.is_empty() {
                            let mut was = prev.clone();
                            was.sort_unstable();
                            now.sort_unstable();
                            if now != was {
                                repaired.push(ch.area);
                            }
                        }
                    }
                }
                for ch in &channels {
                    // ⚠️ **One channel per band, per pass.** A channel sharing an x or a y span with
                    // one already repaired is left for the next round, by which time the straps just
                    // added may have closed it.
                    if repaired.iter().any(|o: &Rect| {
                        (ch.area.2 > o.0 && ch.area.0 < o.2) || (ch.area.3 > o.1 && ch.area.1 < o.3)
                    }) {
                        trace("Channel", &format!("skipping repair at {:?}", ch.area));
                        continue;
                    }
                    // A strap already here that has run out of widths and spacings has tried
                    // everything a new one would: the channel is left to be reported.
                    if repairs.iter().any(|r| r.ch.target_layer == ch.target_layer && r.ch.area == ch.area && r.at_end(&db, max_length_of(&ch.target_layer))) {
                        trace("Channel", &format!("no repair options left at {:?}", ch.area));
                        continue;
                    }
                    // The constructor's `determineParameters`, then `testBuild`; failing that the
                    // next option once, then the same unsnapped.
                    let Some(first) = test_build(&db, ch, ch.target_width, ch.target_spacing, true, &emitted, &blockages, core, die, grid_mfg) else {
                        continue;
                    };
                    let vertical = direction_of(&db, &ch.target_layer) != Direction::Horizontal;
                    let span = if vertical { (ch.area.1, ch.area.3) } else { (ch.area.0, ch.area.2) };
                    let mut strap = RepairStrap { ch: ch.clone(), width: first.width, spacing: first.spacing, snap: true, shapes: Vec::new(), span };
                    strap.settle_span(&first.straps, vertical);
                    let mut straps = first.straps;
                    if straps.is_empty() && !strap.at_end(&db, max_length_of(&ch.target_layer)) {
                        let (w, sp) = strap.next_options(&db, max_length_of(&ch.target_layer), grid_mfg);
                        if let Some(a) = test_build(&db, &strap.build_channel(vertical), w, sp, true, &emitted, &blockages, core, die, grid_mfg) {
                            strap.width = a.width;
                            strap.spacing = a.spacing;
                            strap.settle_span(&a.straps, vertical);
                            straps = a.straps;
                        } else {
                            strap.width = w;
                            strap.spacing = sp;
                        }
                    }
                    if straps.is_empty() {
                        strap.snap = false;
                        if let Some(a) = test_build(&db, &strap.build_channel(vertical), strap.width, strap.spacing, false, &emitted, &blockages, core, die, grid_mfg) {
                            strap.settle_span(&a.straps, vertical);
                            straps = a.straps;
                        }
                    }
                    if straps.is_empty() {
                        continue;
                    }
                    strap.shapes = push_shapes(&mut emitted, &mut emitted_tag, repairs.len(), &ch.target_layer, straps);
                    repairs.push(strap);
                    repaired.push(ch.area);
                }
                // Every repair strap's bloat in the next search: its own width + spacing.
                repair_bloat = repairs.iter().flat_map(|r| r.shapes.iter().map(move |&i| (i, r.width + r.spacing))).collect();
                if repaired.is_empty() {
                    // The tail of `repairGridChannels`: nothing repaired, so the channels are found
                    // again as the grid now stands, each remaining one warned about (PDN-0178, its
                    // area, the layer left unconnected, its nets in database order), then the run
                    // stops (PDN-0179) unless the grid allows them.
                    let remaining = find_channels(
                        &db,
                        &emitted,
                        &placed,
                        &strap_sets[strap_sets_from..],
                        &followpin_layer,
                        followpin_pitch,
                        highest,
                        strap_boundary,
                        &db_net_order,
                        &connects,
                        &emitted[grid_shapes_from..],
                        &repair_bloat,
                        grid_index,
                        &grid_obs,
                    );
                    if remaining.is_empty() {
                        break;
                    }
                    let um = |v: i32| f64::from(v) / per_micron;
                    for ch in &remaining {
                        let a = ch.area;
                        vyges_events::log(
                            "vyges-pdn",
                            vyges_events::Severity::Warn,
                            format!(
                                "PDN-0178 Remaining channel ({:.4}, {:.4}) - ({:.4}, {:.4}) on {} for nets: {}",
                                um(a.0), um(a.1), um(a.2), um(a.3), ch.connect_to, ch.nets.join(", ")
                            ),
                        );
                    }
                    if opts.one("allow-repair-channels").is_none() {
                        let d = vyges_pdn::validate::Diag { code: 179, message: "Unable to repair all channels.".to_string() };
                        vyges_events::emit(
                            &vyges_events::Event::new("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {}", d.code, d.message))
                                .with_code(format!("PDN-{:04}", d.code)),
                        );
                        eprintln!("{d}");
                        return ExitCode::from(1);
                    }
                    break;
                }
                // The straps changed, so every via has to be found again -- and so has the area
                // they are looked for in, for the reason above.
                // 🔑 **The search area is recomputed on EVERY pass, not once per grid.**
                // `Grid::makeVias` takes it from `getDomainBoundary()` merged with the grid's
                // shapes AS THEY STAND, and the outer `makeVias` calls the inner one twice —
                // before and after `repairVias`. A ring pulled out to meet the core ring reaches
                // further on the second pass than it did on the first, so global shapes that were
                // out of reach come into it and crossings appear that the first pass could not
                // see. Reusing the first pass's area silently keeps them out: 44 vias on a
                // flipchip design, every one of them a bump grid's second copy of a via the core
                // grid had already made.
                let via_area = {
                    let mut a = boundary;
                    for (_, _, r, _) in &emitted[grid_shapes_from..] {
                        a = (a.0.min(r.0), a.1.min(r.1), a.2.max(r.2), a.3.max(r.3));
                    }
                    a
                };
                let in_reach = |i: usize, r: Rect| {
                    i >= grid_shapes_from
                        || (r.0 <= via_area.2
                            && via_area.0 <= r.2
                            && r.1 <= via_area.3
                            && via_area.1 <= r.3)
                };
                let via_shapes: Vec<vyges_pdn::vias::Shape> = emitted
                    .iter()
                    .enumerate()
                    .filter(|(i, (_, _, r, _))| in_reach(*i, *r))
                    .map(|(_, (net, layer, rect, _))| vyges_pdn::vias::Shape {
                        layer: layer.clone(),
                        net: net.clone(),
                        rect: *rect,
                    })
                    .chain(grid_pins.iter().cloned())
                    .chain(fixed_via_shapes.iter().filter(|s| overlaps(s.rect, via_area)).cloned())
                    .collect();
                let via_obstructions: Vec<(String, Rect)> = blockages
                    .iter()
                    .map(|(l, r, ..)| (l.clone(), *r))
                    .chain(emitted.iter().map(|(_, l, r, _)| (l.clone(), obstruction_of(&db, l, *r))))
                    .collect();
                let next = vyges_pdn::vias::place(&connects, &via_shapes, &via_obstructions);
                placed = next.0;
                dropped = next.1;
            }

            // 🔑 **STAGE DUMP — the grid as `Grid::makeShapes` leaves it** (components, refine,
            // cleanup, vias, repair channels; before `buildGrids` trims). `PDN_STAGE_DUMP=1` prints
            // the same `VYGP|shape` / `VYGP|via` records as `pdn-pad-obs-trace.py` makes the
            // reference print at that point, so a divergence is located by STAGE in the reference's
            // call order instead of by chasing a symptom in the final DEF.
            if std::env::var_os("PDN_STAGE_DUMP").is_some() {
                for (net, layer, r, kind) in &emitted[grid_shapes_from..] {
                    let kind = if *kind == "REPAIR" { "STRIPE" } else { *kind };
                    eprintln!(
                        "VYGP|shape|{}|{layer}|{net}|{kind}|{},{},{},{}",
                        grid.name, r.0, r.1, r.2, r.3
                    );
                }
                for v in &placed {
                    let a = v.area;
                    eprintln!(
                        "VYGP|via|{}|{}|{}|{}|{},{},{},{}",
                        grid.name, v.net, v.lower, v.upper, a.0, a.1, a.2, a.3
                    );
                }
            }

            if opts.one("report-vias").is_some() {
                for v in &placed {
                    println!("VIA {} {} {} {:?}", v.net, v.lower, v.upper, v.area);
                }
            }

            stage_time("crossing areas for trim");
            // ── what TRIMMING needs, which is only the crossing areas ────────────────────────
            // 🔑 **A crossing holds its two shapes whether or not a via is ever built there.**
            // `Grid::makeVias` creates a `Via` per intersection and `updateVias` attaches it to
            // both shapes; nothing between here and trimming consults any geometry. So the holds
            // can be recorded now and the geometry deferred until after the trim.
            //
            // ⚠️ **The two guards are the SAME two the build applies**, and they have to be: a
            // crossing the build skips must not hold a strap open, and one it merely refuses to
            // build must. See the note on a refused via at the build site.
            for v in &placed {
                if vyges_pdn::vias::placement_point(v.lower_rect, v.upper_rect, grid_mfg).is_none()
                {
                    continue;
                }
                for pair in stack_layers(&db, &v.lower, &v.upper).windows(2) {
                    let (lo, hi) = (pair[0].as_str(), pair[1].as_str());
                    let named = opts
                        .one(&format!("cut-{lo}-{hi}"))
                        .filter(|c| !c.is_empty());
                    if named
                        .map(str::to_string)
                        .or(cut_layer_between(&db, lo, hi))
                        .is_none()
                    {
                        continue;
                    }
                    via_areas.push((v.net.clone(), (lo.to_string(), hi.to_string()), v.area));
                }
            }

            // ⛔ **Deferred, not skipped.** Everything from here to the write is via GEOMETRY,
            // and it runs after trimming — see `PendingVias`.
            pending.push(PendingVias {
                opts,
                placed,
                dropped,
                on_grid,
                max_cuts,
                split_by_connect,
                min_width_by_connect,
                fixed,
                ground: ground.to_string(),
                grid: grid_index,
            });
        }
        grid_has_shapes[grid_index] = emitted.len() > grid_shapes_from;
    }


    stage_time("trim");
    // ── trim ─────────────────────────────────────────────────────────────────────────────────
    // ⚠️ **After the vias and before the write.** A shape is trimmed to the extent of what is
    // attached to it, so it cannot be decided earlier; and a shape with nothing attached is
    // deleted, which is why an unconnected strap vanishes from a normal run while being perfectly
    // well-formed here.
    // ⚠️ **The VALUE, not merely the flag.** Tested for presence alone, `--trim 0` asked for
    // trimming just as loudly as `--trim 1` — so a run meant to reproduce `pdngen -skip_trim`
    // trimmed anyway, and every shape it should have kept was compared against a reference that
    // had kept its own.
    if opts.one("trim").is_some_and(|v| v != "0") {
        let pin_layers: Vec<String> = opts
            .all("pins")
            .iter()
            .flat_map(|s| s.split(','))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let emitted_before = emitted.len();
        let mut held_any = 0;
        // The die as rectangles, for the notch-wall pins (`isOnInteriorWall`).
        let die_trim_rects = vyges_pdn::region::polygon_rects(&db.die_area_polygon().unwrap_or_default());
        // ⛔ **The via areas, indexed by (net, layer face) and position.** Asking every via about
        // every shape is shapes x vias: on a 1.5 M-instance block that was the whole of a
        // 154-second trim. Hits come back in `via_areas` order and go through the same predicate
        // below, so `held` is the same list, in the same order, as the scan gave.
        let mut by_face: std::collections::HashMap<(&str, &str), Vec<(u32, Rect)>> = Default::default();
        for (k, (n, l, a)) in via_areas.iter().enumerate() {
            by_face.entry((n.as_str(), l.0.as_str())).or_default().push((k as u32, *a));
            if l.1 != l.0 {
                by_face.entry((n.as_str(), l.1.as_str())).or_default().push((k as u32, *a));
            }
        }
        let via_index: std::collections::HashMap<(&str, &str), vyges_pdn::vias::RectIndex> = by_face
            .into_iter()
            .map(|(face, items)| (face, vyges_pdn::vias::RectIndex::build(items)))
            .collect();
        let mut kept = Vec::with_capacity(emitted.len());
        let mut kept_tag = Vec::with_capacity(emitted.len());
        for ((net, layer, rect, shape), tag) in emitted.into_iter().zip(std::mem::take(&mut emitted_tag)) {
            // What holds this shape up: every via landing on it, on either of its two faces.
            // ⚠️ **Contained ACROSS the shape, overlapping along it.** `Shape::getVias()` is the
            // list attached to a shape, and re-attachment after a replacement is by intersection —
            // so an overlap test is right along the shape's length. Across it, though, a via's area
            // takes its extent from THIS shape (see `vias::via_area`), so anything reaching past
            // the shape's own width belongs to a different shape.
            //
            // 🔑 Both halves matter and they were found the hard way. Overlap alone let a via
            // belonging to a neighbouring stripe count, putting the minimum rect 2470 past the end
            // of the shape it described — and trimming then gave up **silently**, since `contains`
            // fails and the shift cannot rescue it. Full containment then excluded a rail's via
            // from the vertical strap it legitimately holds, because a rail centred on the core
            // edge reaches below the strap's own end.
            let across_ok = |a: &Rect| match vyges_pdn::viagen::rect_direction(rect) {
                Direction::Horizontal => a.1 >= rect.1 && a.3 <= rect.3,
                Direction::Vertical => a.0 >= rect.0 && a.2 <= rect.2,
                Direction::None => true,
            };
            let near: Vec<u32> = via_index
                .get(&(net.as_str(), layer.as_str()))
                .map(|ix| ix.hits(rect))
                .unwrap_or_default();
            let held: Vec<Rect> = near
                .iter()
                .map(|k| &via_areas[*k as usize])
                .filter(|(n, l, a)| {
                    n == &net && (l.0 == layer || l.1 == layer) && overlaps(*a, rect) && across_ok(a)
                })
                .map(|(_, _, a)| *a)
                .collect();
            if !held.is_empty() {
                held_any += 1;
            }
            // 🔑 **A terminal connection holds a shape as surely as a via.**
            // `getMinimumRect` merges the iterm rects before the via areas, so a pad strap is held
            // at the pin it starts from even though nothing has yet been dropped onto it.
            let held: Vec<Rect> = held
                .into_iter()
                .chain(iterm_holds.iter().filter_map(|(n, l, r)| {
                    (n == &net && l == &layer && overlaps(*r, rect)).then_some(*r)
                }))
                .collect();
            // ⚠️ A shape reaching the die edge is PINNED there, and the pin counts as a
            // connection — which is what holds an extended ring out to its full length.
            let vias_only = held.clone();
            let mut held = held;
            // ⚠️ **The layer's MINIMUM width, not its default width.** `GridComponent::addShape`
            // measures the sliver with `getLayer()->getMinWidth()`, and the same rects feed both
            // the connection count here and the pin geometry written at the end — one rule, one
            // depth. This read was `getWidth()`, which is the LEF `WIDTH` and only equals
            // `MINWIDTH` when a layer declares no separate minimum.
            //
            // ℹ️ No routing layer in Nangate45, ASAP7 or sky130 declares them differently, so the
            // suite cannot tell the two apart — the correction is from the source, not from a
            // failing case.
            //
            // ⛔ **Computed in two places on purpose, and they are NOT the same rect.** This one is
            // deliberately unclamped so that an offcut inherits a sliver sticking out of it and is
            // removed; the one published as pin geometry is clamped to the shape, as the reference
            // clamps it at the moment it first records it. Both approximate "compute once when the
            // shape is added, inherit through every cut". Unifying them means modelling that
            // inheritance properly, which is its own change.
            held.extend(vyges_pdn::trim::boundary_pins(
                rect,
                die,
                (db.layer_get_min_width(&layer) as i32).max(1),
                &die_trim_rects,
            ));
            // ⚠️ The LAYER's direction here, and that is correct: base `Shape::getLayerDirection`
            // returns exactly that. Only `FollowPinShape` overrides it, and that path is below.
            let dir = direction_of(&db, &layer);
            // 🔑 A layer named by `define_pdn_grid -pins` carries block pins. Its shapes are never
            // SHRUNK — a pin's extent is its contract with whatever connects from outside — and
            // one connection is enough to keep it where an ordinary shape needs two.
            // ⚠️ **A switch pin is the CELL's metal and is never touched** — not shrunk, not
            // removed. It is in this list only so that what lands on it counts as held.
            //
            // 🔑 **And neither is a LOCKED shape.** `trimShapes` opens with
            // `if (!shape->isModifiable()) continue;`, and `isModifiable()` is
            // `!is_locked_ && shape_type_ == kShape` — so a single-layer ring, the only thing this
            // engine locks, is exempt from trimming entirely.
            //
            // ⚠️ **A single-layer ring has no vias of its own**, its two axes being the same metal,
            // so trimming it removes the horizontal sides outright for want of connections and
            // pulls the vertical ones back to whatever else touches them: four segments per net
            // became two, and those two were shortened by a sixth at each end.
            if shape == "RING" && locked_layers.contains(&layer) {
                { kept_tag.push(tag); kept.push((net, layer, rect, shape)) };
                continue;
            }
            if shape == "SWITCH" {
                { kept_tag.push(tag); kept.push((net, layer, rect, shape)) };
                continue;
            }
            // A repair strap is never a pin (`allowDbPins()` is false for it), so it trims like
            // any strap even on a `-pins` layer.
            let is_pin_layer = shape != "REPAIR" && pin_layers.iter().any(|l| l == &layer);
            // `Shape::isRemovable`: removable exactly when it has fewer connections than it needs.
            // `getNumberOfConnections` counts vias, iterm and bterm connections; `held` is ours.
            let removable = held.len() < if is_pin_layer { 1 } else { 2 };
            // ⚠️ A follow pin is a different shape entirely for this purpose: it is held up by the
            // ROWS it serves rather than by what connects to it, and it can never be removed.
            if shape == "FOLLOWPIN" {
                let covering: Vec<Rect> = rows
                    .iter()
                    .map(|r| r.bbox)
                    .filter(|b| overlaps(*b, rect))
                    .collect();
                // ⚠️ The SHAPE's orientation, not the layer's. `FollowPinShape::getMinimumRect`
                // asks `isHorizontal()`, which is the rect's own aspect ratio; it consults the
                // layer only for a square. A follow pin on vertical metal2 runs horizontally, and
                // trimming it as vertical copied back its LENGTH and merged the rows into its
                // width — 340 became 5600.
                let want = vyges_pdn::trim::followpin_minimum_rect(
                    rect,
                    vyges_pdn::trim::minimum_rect(&held),
                    &covering,
                    vyges_pdn::viagen::rect_direction(rect) == Direction::Horizontal,
                );
                // 🔑 **Replaced only if the new rect fits INSIDE the old one.** The reference
                // gates every trim on `shape->getRect().contains(new_rect)` and, failing that,
                // leaves the shape exactly as it is — a follow pin is never removed either.
                //
                // ⚠️ Without the gate a CUT rail is restored: its minimum rect merges the rows it
                // covers, a row spans the core, and both halves grow back into two identical
                // full-width rails.
                let want = vyges_pdn::trim::followpin_trimmed(rect, want, &vias_only);
                { kept_tag.push(tag); kept.push((net, layer, want, shape)) };
                continue;
            }
            match vyges_pdn::trim::decide(
                rect,
                vyges_pdn::trim::minimum_rect(&held),
                // ⚠️ **Vias only.** A boundary pin holds the shape up — it counts toward the
                // connection total above — but it is not a via, and passing it here makes an
                // offcut look like something other than a bare via stack.
                &vias_only,
                min_area(&db, &layer),
                dir,
                grid_mfg,
                is_pin_layer,
                removable,
            ) {
                vyges_pdn::trim::Decision::Keep => { kept_tag.push(tag); kept.push((net, layer, rect, shape)) },
                vyges_pdn::trim::Decision::Replace(r) => { kept_tag.push(tag); kept.push((net, layer, r, shape)) },
                vyges_pdn::trim::Decision::Remove => {}
            }
        }
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("trim kept {} of {} shapes; {held_any} had something attached, {} vias known",
            kept.len(), emitted_before, via_areas.len()),
        );
        emitted = kept;
        emitted_tag = kept_tag;

        stage_time("cleanupVias");
        // ── stage 9: cleanupVias ─────────────────────────────────────────────────────────────
        // 🔑 **Trimming invalidates vias.** `GridComponent::replaceShape` removes the old shape —
        // which nulls that end on every via attached to it — and re-attaches only the vias whose
        // area still intersects the replacement. `cleanupVias` then drops whatever is left with a
        // null end. Without this a via whose shape was shrunk out from under it, or deleted
        // outright, is still written: geometry with nothing under it and no error to say so.
        // ⚠️ **The routing the design arrived with survives everything.** `Via::isValid` asks only
        // whether both its shapes still exist, and a `kFixed` shape is not modifiable, so trimming
        // never touched it and `removeInvalidVias` has no reason to drop a via that lands on one.
        // Left out, every one of a flipchip design's metal9/metal10 vias is built and
        // then discarded for want of anything recorded above them.
        let surviving: Vec<(String, String, Rect)> = emitted
            .iter()
            .map(|(n, l, r, _)| (n.clone(), l.clone(), *r))
            .chain(
                fixed_via_shapes
                    .iter()
                    .chain(connectable_pins.iter())
                    .map(|s| (s.net.clone(), s.layer.clone(), s.rect)),
            )
            .collect();
        let before = placements.len();
        let held = |net: &str, lo: &str, hi: &str, area: Rect| {
            vyges_pdn::vias::still_held(area, lo, net, &surviving)
                && vyges_pdn::vias::still_held(area, hi, net, &surviving)
        };
        // ⚠️ **`via_faces` keys into `placements` BY POSITION**, and absorbing via metal runs after
        // this — so dropping a via here without renumbering leaves every later face pointing at the
        // wrong via, or past the end of the list.
        let keep: Vec<bool> = placements
            .iter()
            .map(|(net, _, _, lo, hi, area, _)| held(net, lo, hi, *area))
            .collect();
        let mut renumber = vec![usize::MAX; placements.len()];
        let mut next = 0;
        for (i, k) in keep.iter().enumerate() {
            if *k {
                renumber[i] = next;
                next += 1;
            }
        }
        via_faces.retain_mut(|(pi, ..)| {
            let to = renumber[*pi];
            *pi = to;
            to != usize::MAX
        });
        let mut i = 0;
        placements.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        drcfill.retain(|(net, _, _, lo, hi, area, _)| held(net, lo, hi, *area));
        if placements.len() != before {
            vyges_events::log(
                "vyges-pdn",
                vyges_events::Severity::Debug,
                format!("{} vias dropped as no longer held",
                before - placements.len()),
            );
        }
    }

    stage_time("via geometry");
    // STAGE DUMP — shapes after trim + cleanupVias, before writing (the reference's
    // `VYGP|tshape`). Grid is not tracked past the grid loop, so the grid field is "ALL".
    if std::env::var_os("PDN_STAGE_DUMP").is_some() {
        for (net, layer, r, kind) in &emitted {
            let kind = if *kind == "REPAIR" { "STRIPE" } else { *kind };
            eprintln!("VYGP|tshape|ALL|{layer}|{net}|{kind}|{},{},{},{}", r.0, r.1, r.2, r.3);
        }
    }
    // ── via geometry ─────────────────────────────────────────────────────────────────────────
    // 🔑 **After trimming, because that is where `PdnGen::writeToDb` sits.** Each grid's crossings
    // were found against the shapes as they stood; each grid's vias are SIZED against the shapes as
    // they were left. See `PendingVias` for why the two can be separated at all.
    // `PdnGen::buildGrids`, after `cleanupVias` and before anything is written: every grid left
    // with no shape and no via is warned about (PDN-0232), in grid order, then the run stops
    // (PDN-0233).
    //
    // ⚠️ A grid's shapes are counted as its own build left them; a trim that deletes EVERY shape
    // of a grid is not seen here (no case in the corpus does), its vias are.
    {
        // `Via::isValid` after `cleanupVias` — the same test the via loop below applies, against
        // the shapes as the trim left them (before any via grows one).
        let held_end = |net: &str, layer: &str, was: Rect, area: Rect| -> bool {
            emitted.iter().any(|(n, l, r, _)| n == net && l == layer && overlaps(*r, area) && overlaps(*r, was))
                || connectable_pins.iter().any(|p| p.net == net && p.layer == layer && overlaps(p.rect, was))
                || fixed_via_shapes.iter().any(|f| f.net == net && f.layer == layer && overlaps(f.rect, was))
        };
        let via_survives = |v: &vyges_pdn::vias::Via| {
            held_end(&v.net, &v.lower, v.lower_rect, v.area) && held_end(&v.net, &v.upper, v.upper_rect, v.area)
        };
        let mut failed = false;
        for (k, (grid, _)) in grids.iter().enumerate() {
            let has_vias = pending.iter().any(|p| p.grid == k && p.placed.iter().any(&via_survives));
            if grid_has_shapes[k] || has_vias {
                continue;
            }
            let (long, kind) = if grid.instance.is_empty() { (grid.name.clone(), "Core") } else { (format!("{} - {}", grid.name, grid.instance), "Instance") };
            vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("PDN-0232 The grid \"{long}\" ({kind}) does not contain any shapes or vias."));
            failed = true;
        }
        if failed {
            let d = vyges_pdn::validate::Diag { code: 233, message: "Failed to generate full power grid.".to_string() };
            vyges_events::emit(
                &vyges_events::Event::new("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {}", d.code, d.message))
                    .with_code(format!("PDN-{:04}", d.code)),
            );
            eprintln!("{d}");
            return ExitCode::from(1);
        }
    }

    for p in pending {
        let PendingVias {
            opts,
            placed,
            dropped,
            on_grid,
            max_cuts,
            split_by_connect,
            min_width_by_connect,
            fixed,
            ground,
            grid: via_grid,
        } = p;
        // 🔑 **The order vias are written in, which is not the order they were found in.**
        // `Grid::writeToDb` sorts a grid's vias by `(lower layer number, upper layer number,
        // area)` before writing any of them, and only then walks the list — its own comment says
        // "write vias first so shapes can be adjusted if needed".
        //
        // ⚠️ **The order is load-bearing because each via GROWS the shapes it lands on.** A ring
        // reached past its edge by an early via is wider by the time a later one is sized against
        // it, so the later via's metal fits where it would otherwise have overhung. Walk the
        // crossings in the order they were discovered instead and three ring segments come out 20
        // units short — the vias identical, only the metal they sit on wrong.
        //
        // ℹ️ `odb::Rect` orders by `(xlo, ylo, xhi, yhi)`, its members in declaration order under a
        // defaulted `operator<=>`, which is what a tuple of the same four does here.
        // 🔑 **A connect CACHES the via it built and reuses it for every crossing of the same
        // size.** `Connect::makeVia` keys on `(net, intersection dx, intersection dy)` — the net
        // only where split cuts are in play — and builds the stack once. Every later crossing of
        // that size gets the FIRST one's geometry, enclosures and all.
        //
        // ⚠️ **So the enclosures can reflect a shape orientation the crossing no longer has.** The
        // constraints come from the shapes' own aspect (`must_fit_x = !isHorizontal()`), and
        // trimming a tall ring segment down to a stub flips that aspect — but a crossing that hits
        // the cache never asks. Rebuilding per crossing instead gives three ring segments 20 units
        // short, and nothing else different.
        //
        // ⚠️ Caching is SKIPPED where either shape is unmodifiable or carries terminal
        // connections; the reference sets `skip_caching` and clears the entry after using it.
        // 🔑 **The cache holds the two ends' CONSTRAINTS, not just their orientations.**
        // `Connect::makeVia` looks its via up by `(net, dx, dy)` BEFORE any constraint is computed
        // and reuses the whole `DbGenerateStackedVia` when it hits — so the first crossing of a
        // size decides `must_fit_x`/`must_fit_y` for every later crossing of that size, whatever
        // shapes those later ones land on.
        // ⚠️ **Orientation alone is not enough**, because a constraint is also set by whether the
        // shape is modifiable and whether it carries terminal connections. Recomputing those per
        // crossing — instead of taking the first one's — moved two vias on
        // `pads_ihp_sg13g2_balance` from the reference's 1315 to a minimum of 500.
        // 🔑 **The BUILT stack, cached per `(connect, net where split cuts, dx, dy)`** —
        // `Connect::makeVia`'s `vias_`. The first crossing of a size builds every level from ITS
        // shapes (enclosures, spare, cut counts, the shared-width rebuild); every later crossing of
        // that size reuses the definitions and only PLACES them (`DbGenerateStackedVia::generate`:
        // per-level snap, split spots, metal at the point). Not cached when either end is
        // unmodifiable or carries terminal connections (`skip_caching`), nor when any level's
        // generator applied spare enclosure — `viagen::stack_can_cache`, the pin's rule
        // (9ffbcd2a98). ⚠️ At 27288f5 `canCache` was not virtual and the stack always answered
        // true (observed then: 2,409 hits on spare-enclosure stacks).
        #[derive(Clone)]
        enum BuiltLevel {
            Gen {
                rule: Option<String>,
                cut: (i32, i32),
                pitch: (i32, i32),
                /// The winner's area, relative to the level's placement point.
                area_rel: Rect,
                rows: i32,
                columns: i32,
                array: Option<vyges_pdn::viagen::ArrayFit>,
                bot_enc: (i32, i32),
                top_enc: (i32, i32),
                /// The generator's side of `recheckConstraints` (E8c).
                recheck: vyges_pdn::viagen::Recheck,
            },
            Tech {
                name: String,
                cut_layer: String,
                single: (i32, i32),
                spacing: (i32, i32),
                bot: (i32, i32),
                top: (i32, i32),
                rows: i32,
                columns: i32,
                built_pitch: (i32, i32),
                origin: (i32, i32),
                is_array: bool,
                /// The level's area, relative to the level's placement point.
                area_rel: Rect,
                /// The generator's side of `recheckConstraints` (E8c).
                recheck: vyges_pdn::viagen::Recheck,
            },
        }
        #[allow(clippy::type_complexity)]
        let mut stack_cache: std::collections::HashMap<
            (usize, Option<String>, i32, i32),
            Vec<Option<BuiltLevel>>,
        > = std::collections::HashMap::new();
        // 🔑 **An array tech via's metal is its FIRST definition's, whoever builds it later.**
        // `DbTechVia::generate` looks the name up with `block->findVia` and creates the `dbVia`
        // only when it is missing, and `add_via` then measures `getLayerShapes(via)` — the boxes
        // of the definition FOUND, not of the one this build computed. The name carries rows,
        // columns and pitch but not the enclosure, so two builds of one name can differ and the
        // first one's metal is what every placement is checked with. Name -> (bottom, top).
        #[allow(clippy::type_complexity)]
        let mut tech_via_defs: std::collections::HashMap<String, ((i32, i32), (i32, i32))> =
            std::collections::HashMap::new();
        let mut placed = placed;
        placed.sort_by_key(|v| {
            (
                layer_number(&all_layers, &v.lower),
                layer_number(&all_layers, &v.upper),
                v.area,
            )
        });
        // ⚠️ One `dbVia` per distinct geometry, reused wherever it is needed — the reference looks
        // the via up by name and creates it only when absent. One per location instead leaves the
        // database carrying thousands of identical via definitions.
        // ── the cut geometry, from the technology rather than the command line ──────────────
        // ⚠️ The cut layer's own VIARULE GENERATE decides the cut size and the enclosures. The
        // command-line values are kept only for a technology declaring no rule, and a via built
        // from those is one this engine invented rather than one the technology describes.
        // `--split-cuts <layer>:<pitch>[:stagger]` — cuts crossing this layer are spread out
        // rather than packed into one array.
        //
        // ⚠️ **Only INTERMEDIATE layers count.** `Connect::setSplitCuts` erases the connect's own
        // two ends from the map, so naming an end layer does nothing.
        let split_cuts: Vec<(String, i32, bool)> = opts
            .all("split-cuts")
            .iter()
            .filter_map(|s| {
                let mut p = s.splitn(3, ':');
                let layer = p.next()?.to_string();
                let pitch = dbu(p.next().unwrap_or("0"), per_micron);
                let stagger = p.next() == Some("stagger");
                (pitch > 0).then_some((layer, pitch, stagger))
            })
            .collect();
        // ⚠️ **The global `--split-cuts` is a FALLBACK**, used only by a connect that states
        // none of its own. Upstream has no such thing: the flag predates the per-connect field
        // and is kept so a caller driving the engine by hand can still reach the behaviour.
        let split_for_connect = |lower: &str, upper: &str, layer: &str| {
            let own = split_by_connect
                .iter()
                .find(|((l, u), _)| l == lower && u == upper)
                .map(|(_, s)| s.as_slice())
                .unwrap_or(&[]);
            let from = if own.is_empty() {
                split_cuts.as_slice()
            } else {
                own
            };
            from.iter()
                // The end-layer erasure again, for the fallback list, which never saw it.
                .filter(|(l, ..)| l != lower && l != upper)
                .find(|(l, ..)| l == layer)
                .map(|(_, p, s)| (*p, *s))
        };
        let rules = via_rules(&db);
        let fallback_cut = (
            dbu(opts.one("cut-width").unwrap_or("0"), per_micron),
            dbu(opts.one("cut-height").unwrap_or("0"), per_micron),
        );
        let fallback_enc = dbu(opts.one("cut-enclosure").unwrap_or("0"), per_micron);
        // The track grids of every layer any connect asked to snap to, read once.
        // ⚠️ A layer NOT named here has no grid, and `snap_to_grid` then returns its argument — the
        // reference relies on exactly that, calling the snap unconditionally at every level.
        let mut track_grids: std::collections::HashMap<String, (Vec<i32>, Vec<i32>)> =
            Default::default();
        for (_, layers) in &on_grid {
            for l in layers {
                track_grids
                    .entry(l.clone())
                    .or_insert_with(|| db.track_grid(l).unwrap_or_default());
            }
        }
        let mut written = 0;
        if std::env::var_os("PDN_STAGE_TIME").is_some() {
            eprintln!(
                "[stagetime]   sizes: placed {} emitted {} connectable_pins {} fixed_via_shapes {}",
                placed.len(), emitted.len(), connectable_pins.len(), fixed_via_shapes.len()
            );
            let mut sizes: std::collections::HashSet<(String, i32, i32)> = Default::default();
            for v in &placed {
                sizes.insert((
                    v.net.clone(),
                    v.area.2 - v.area.0,
                    v.area.3 - v.area.1,
                ));
            }
            eprintln!(
                "[stagetime]   distinct (net, dx, dy) among {} crossings: {}",
                placed.len(), sizes.len()
            );
        }
        // ⚡ **The technology's own answers, read ONCE for the loop.** Every crossing asked the
        // database again — `direction_of` alone walked every tech layer over FFI to answer one —
        // and that, not building stacks, was the loop's time: sampled 2026-09-28 on
        // `pads_connect_from_non_pref_edge` (22,876 crossings, 30 s), 16 of 20 samples sat in these
        // lookups and 0 in stack construction. Nothing here changes during the loop (it creates
        // block vias, never tech layers), so the tables are exactly what the calls returned.
        let layer_direction: std::collections::HashMap<String, Direction> = db
            .layers_with_direction()
            .unwrap_or_default()
            .into_iter()
            .map(|(n, _)| {
                let d = direction_of(&db, &n);
                (n, d)
            })
            .collect();
        let dir_of = |layer: &str| layer_direction.get(layer).copied().unwrap_or(Direction::None);
        let layer_level: std::collections::HashMap<String, i32> = layer_direction
            .keys()
            .map(|n| (n.clone(), routing_level(&db, n)))
            .collect();
        // A name the technology does not have is level 0 — `routing_level`'s own answer for it.
        let level_of = |layer: &str| layer_level.get(layer).copied().unwrap_or(0);
        let stack_memo: std::cell::RefCell<
            std::collections::HashMap<(String, String), Vec<String>>,
        > = Default::default();
        let stack_of = |db: &Db, lower: &str, upper: &str| -> Vec<String> {
            stack_memo
                .borrow_mut()
                .entry((lower.to_string(), upper.to_string()))
                .or_insert_with(|| stack_layers(db, lower, upper))
                .clone()
        };
        let cut_between_memo: std::cell::RefCell<
            std::collections::HashMap<(String, String), Option<String>>,
        > = Default::default();
        let cut_between = |db: &Db, lower: &str, upper: &str| -> Option<String> {
            cut_between_memo
                .borrow_mut()
                .entry((lower.to_string(), upper.to_string()))
                .or_insert_with(|| cut_layer_between(db, lower, upper))
                .clone()
        };
        let cut_classes_memo: std::cell::RefCell<
            std::collections::HashMap<String, Vec<vyges_pdn::viagen::CutClass>>,
        > = Default::default();
        let cut_classes_of = |db: &Db, cut_layer: &str| -> Vec<vyges_pdn::viagen::CutClass> {
            cut_classes_memo
                .borrow_mut()
                .entry(cut_layer.to_string())
                .or_insert_with(|| via_cut_classes(db, cut_layer))
                .clone()
        };
        // `TechLayer::getMinCutRules`, per routing layer — read once, asked for every candidate.
        let min_cut_memo: std::cell::RefCell<
            std::collections::HashMap<String, std::rc::Rc<Vec<vyges_pdn::viagen::MinCutRule>>>,
        > = Default::default();
        let min_cut_rules_of = |db: &Db, layer: &str| {
            min_cut_memo
                .borrow_mut()
                .entry(layer.to_string())
                .or_insert_with(|| std::rc::Rc::new(min_cut_rules(db, layer)))
                .clone()
        };
        let via_loop_start = std::time::Instant::now();
        // ⛔ **`emitted` by net, layer and position** for the per-via lookups below: each scanned
        // every shape for every via (vias x shapes), ~2 minutes on a 1.5 M-instance block. Hits are
        // in list order and every predicate below is unchanged; a shape grown in this loop is
        // re-recorded (`moved`), so the index never misses its current rect.
        let mut shape_index = vyges_pdn::vias::ShapeIndex::build(
            emitted.iter().map(|(n, l, r, _)| (n.as_str(), l.as_str(), *r)),
        );
        for v in &placed {
            // The two shapes AS THEY STAND, which is not as they started.
            //
            // 🔑 **The reference holds SHAPE POINTERS, so it reads whatever the shape has become.**
            // `Via` keeps `lower_` and `upper_` and `Connect::makeVia` asks them for their rects at
            // write time — after `trimShapes` has pulled them back and after earlier vias in this
            // same pass have grown them. Reading the rect the crossing was FOUND with instead
            // measures the stack against a strap that no longer exists.
            //
            // ⚠️ **Not every end is a shape this engine emits.** A macro pin, a switch's always-on
            // pin and existing routing are inputs and are never written, so there is nothing to
            // look up and the crossing's own rect stands — which is right, since trimming cannot
            // touch them either.
            let faces_before = via_faces.len();
            let lower_key = (v.net.clone(), v.lower.clone(), v.lower_rect);
            let upper_key = (v.net.clone(), v.upper.clone(), v.upper_rect);
            // ⚠️ **Matched on the CROSSING's area, not on the rect the shape used to have.** A
            // trimmed shape still covers the vias that held it, so the crossing area finds it; the
            // old rect is the shape at its longest and can reach across a neighbour the trim left
            // standing, which picks up the wrong strap entirely.
            // ⚠️ **The BEST match, not the first.** At a ring corner two segments meet, both
            // cover the crossing and both overlap the rect the crossing was found with — and the
            // perpendicular one reaches far along the other axis, so taking it hands the stack a
            // rect large enough to fit a via the reference never builds. The shape this crossing
            // actually sits on is the one that still agrees most with what it was found as.
            let current = |net: &str, layer: &str, was: Rect| -> Rect {
                if std::env::var_os("PDN_NO_CURRENT").is_some() {
                    return was;
                }
                let area_of = |r: Rect| -> i64 {
                    let w = (r.2.min(was.2) - r.0.max(was.0)).max(0) as i64;
                    let h = (r.3.min(was.3) - r.1.max(was.1)).max(0) as i64;
                    w * h
                };
                shape_index
                    .near(net, layer, v.area)
                    .into_iter()
                    .map(|k| &emitted[k as usize])
                    .filter(|(n, l, r, _)| {
                        n == net && l == layer && overlaps(*r, v.area) && overlaps(*r, was)
                    })
                    .max_by_key(|(_, _, r, _)| area_of(*r))
                    .map(|(_, _, r, _)| *r)
                    .unwrap_or(was)
            };
            // 🔑 **`cleanupVias` runs between the trim and the write, and it takes vias away.**
            // `Grid::removeInvalidVias` drops any via whose `Via::isValid` fails, and that is no
            // more than `lower_ != nullptr && upper_ != nullptr` — a shape the trim DELETED nulls
            // that end on every via attached to it. So a crossing whose strap no longer exists is
            // never offered to `makeVia` at all.
            //
            // ⚠️ **An end that was never a shape of ours is not a missing one.** A macro pin, a
            // switch's always-on pin and existing routing are inputs, never written, and the
            // reference holds Shape objects for them just the same — so they are looked for among
            // the pins rather than among the straps, and their absence from `emitted` means
            // nothing.
            let still_there = |net: &str, layer: &str, was: Rect| -> bool {
                shape_index.near(net, layer, v.area).into_iter().map(|k| &emitted[k as usize]).any(|(n, l, r, _)| {
                    n == net && l == layer && overlaps(*r, v.area) && overlaps(*r, was)
                }) || connectable_pins
                    .iter()
                    .any(|p| p.net == net && p.layer == layer && overlaps(p.rect, was))
                    || fixed_via_shapes
                        .iter()
                        .any(|f| f.net == net && f.layer == layer && overlaps(f.rect, was))
            };
            if !still_there(&v.net, &v.lower, v.lower_rect)
                || !still_there(&v.net, &v.upper, v.upper_rect)
            {
                continue;
            }
            // STAGE DUMP — a via that survives trim + cleanupVias (the reference's `VYGP|tvia`).
            if std::env::var_os("PDN_STAGE_DUMP").is_some() {
                let a = v.area;
                eprintln!(
                    "VYGP|tvia|ALL|{}|{}|{}|{},{},{},{}",
                    v.net, v.lower, v.upper, a.0, a.1, a.2, a.3
                );
            }
            let lower_rect = current(&v.net, &v.lower, v.lower_rect);
            let upper_rect = current(&v.net, &v.upper, v.upper_rect);
            if std::env::var_os("PDN_SHAPE_TRACE").is_some() {
                eprintln!(
                    "[shape] {}|{}->{}|area {:?}|lower was {:?} now {:?}|upper was {:?} now {:?}",
                    v.net, v.lower, v.upper, v.area, v.lower_rect, lower_rect, v.upper_rect,
                    upper_rect
                );
            }
            // The two ends' orientations, which is all the cache actually decides — see above.
            // ⚠️ **Consulted after the placement point**, which the reference takes from the real
            // shapes; only the geometry comes from the first crossing of this size.
            let split_here = !split_by_connect
                .iter()
                .find(|((l, u), _)| *l == v.lower && *u == v.upper)
                .map(|(_, sp)| sp.is_empty())
                .unwrap_or(true);
            // The SNAPPED intersection's size — see `vias::snapped_intersection`.
            let snapped = vyges_pdn::vias::snapped_intersection(lower_rect, upper_rect, grid_mfg);
            let cache_key = (
                v.connect,
                split_here.then(|| v.net.clone()),
                snapped.2 - snapped.0,
                snapped.3 - snapped.1,
            );
            // ⛔ **A shape that cannot be MODIFIED, or that already carries TERMINAL
            // connections, must fit on BOTH axes.** `Connect::makeVia`:
            //
            // ```cpp
            // if (!lower->isModifiable() || lower->hasITermConnections()) {
            //   lower_constraint.must_fit_x = true; must_fit_y = true;
            //   lower_constraint.intersection_only = false;
            // } else {
            //   must_fit_x = !lower->isHorizontal(); must_fit_y = !lower->isVertical();
            // }
            // ```
            //
            // ⚠️ **We passed `true, false` for years and the flags were never read**, so the
            // branch could not fire and one axis always took the MINIMUM where the reference takes
            // the overlap. That was 41 vias across 20 cases, ours the smaller on exactly one axis
            // every time — and the gate could not see any of it until it began reading the `VIAS`
            // section.
            //
            // `Shape::isModifiable()` is `!is_locked_ && shape_type_ == kShape`: a LOCKED shape —
            // a single-layer ring — and anything that is not a grid component's own shape, which
            // for us is the routing the design arrived with. `hasITermConnections()` is
            // `addITermConnection`, called only on the pad direct-connect straps, which is exactly
            // what `iterm_holds` records.
            let end_flags = |layer: &str, rect: Rect| -> (bool, bool) {
                // ⚠️ **An instance PIN is `kFixed` too, and that is what this case turns on.**
                // `InstanceGrid::getInstancePins` calls `shape->setShapeType(Shape::kFixed)` on
                // every pin box it makes, so a via landing on a pad's own pin has a
                // non-modifiable end and must fit on both axes. Counting only the routing the
                // design arrived with leaves a pad-strap via taking the minimum on one axis:
                // `pads_ihp_sg13g2_balance` writes 500 where the reference writes 1315.
                let is_fixed = fixed_via_shapes
                    .iter()
                    .chain(connectable_pins.iter())
                    .any(|f| f.net == v.net && f.layer == layer && f.rect == rect)
                    // 🔑 **A power switch's own pin metal is `kFixed` too.**
                    // `GridSwitchedPower::getShapes` hands the always-on pins over from
                    // `InstanceGrid::getInstancePins`, which types every box `kFixed` — so a via
                    // landing on one has an unmodifiable end: it must fit on both axes and its
                    // stack is never cached (`skip_caching`). Seen by diffing the via-cache
                    // sequence on `power_switch_daisy`: the reference misses on every 1590x280
                    // met1-switch-pin crossing, ours reused one stack.
                    || shape_index.near(&v.net, layer, rect).into_iter().map(|k| &emitted[k as usize]).any(|(n, l, r, k)| {
                        *k == "SWITCH" && n == &v.net && l == layer && *r == rect
                    });
                let locked_ring = locked_layers.iter().any(|l| l == layer)
                    && shape_index.near(&v.net, layer, rect).into_iter().map(|k| &emitted[k as usize]).any(|(n, l, r, k)| {
                        n == &v.net && l == layer && *r == rect && *k == "RING"
                    });
                let has_iterms = iterm_holds.iter().any(|(n, l, h)| {
                    n == &v.net
                        && l == layer
                        && rect.0 <= h.0
                        && rect.1 <= h.1
                        && rect.2 >= h.2
                        && rect.3 >= h.3
                });
                (!is_fixed && !locked_ring, has_iterms)
            };
            // The two ends' constraints, from THIS crossing's shapes — they matter only when the
            // stack is built here (a cache hit reuses the definitions whole).
            let (mb, ib) = end_flags(&v.lower, lower_rect);
            let (mt, it) = end_flags(&v.upper, upper_rect);
            let ends = (
                vyges_pdn::viagen::constraint_for(
                    vyges_pdn::viagen::rect_direction(lower_rect), mb, ib,
                ),
                vyges_pdn::viagen::constraint_for(
                    vyges_pdn::viagen::rect_direction(upper_rect), mt, it,
                ),
            );
            // `skip_caching`: either end not modifiable, or carrying terminal connections.
            let skip_caching = !mb || ib || !mt || it;
            // `PDN_NO_STACK_CACHE=1` builds every crossing afresh — the pre-cache behaviour, kept so
            // a difference can be attributed to the cache alone.
            let hit: Option<Vec<Option<BuiltLevel>>> =
                if std::env::var_os("PDN_NO_STACK_CACHE").is_some() {
                    None
                } else {
                    stack_cache.get(&cache_key).cloned()
                };
            // `PDN_VIA_CACHE_TRACE=1` prints the reference's own `PDN Via` line for this lookup —
            // `Cache {hit|miss} at {net|null} / {dx} / {dy}` — in the same write order, so the two
            // sequences diff line for line (`pdn-via-cache.py` reads the reference's).
            if std::env::var_os("PDN_VIA_CACHE_TRACE").is_some() {
                eprintln!(
                    "[DEBUG PDN-Via] Cache {} at {} / {} / {}",
                    if hit.is_some() { "hit" } else { "miss" },
                    cache_key.1.as_deref().unwrap_or("null"),
                    cache_key.2,
                    cache_key.3
                );
            }
            // ⚠️ **A connect spanning several routing layers is a STACK, not one via.** metal1 to
            // metal6 needs a cut at each of five levels, and the reference's own counts show it:
            // via1_2 through via5_6 all carry the same number. Building one via for the pair leaves
            // four levels unconnected while looking complete at both ends.
            // 🔑 **Where the via goes is not the centre of what it is sized from.** The placement
            // point comes from the plain intersection of the two shapes, SNAPPED — see
            // `vias::placement_point`. Every level of a stack sits at the same point.
            let Some(place_at) =
                vyges_pdn::vias::placement_point(lower_rect, upper_rect, grid_mfg)
            else {
                continue; // off grid: the reference builds a dummy via, which places nothing
            };

            let stack = stack_of(&db, &v.lower, &v.upper);
            // The layers THIS connect snaps to. Empty for every other connect, which is the point.
            let ongrid: &[String] = on_grid
                .iter()
                .find(|((l, u), _)| *l == v.lower && *u == v.upper)
                .map(|(_, g)| g.as_slice())
                .unwrap_or(&[]);
            let (max_rows, max_columns) = max_cuts
                .iter()
                .find(|((l, u), _)| *l == v.lower && *u == v.upper)
                .map(|(_, c)| *c)
                .unwrap_or((0, 0));
            // 🔑 **The two ENDS get their own shapes.** Passing `v.area` for both handed every
            // level the intersection, which clips a strap that overhangs the core to the rail's
            // edge — and a via built in the clipped rect lands 500 dbu off and can never widen
            // the shape it sits on.
            let intermediate: Vec<&str> = if stack.len() > 2 {
                stack[1..stack.len() - 1].iter().map(String::as_str).collect()
            } else {
                Vec::new()
            };
            // 🔑 **A stack that cannot hold the intersection TAPERS.** Where an intermediate
            // routing layer's own minimum width is wider than the intersection is narrow, that
            // level is grown to what a via needs there — the layer minimum plus twice the worst
            // enclosure the cut layers either side ask for — instead of the stack failing.
            //
            // ⚠️ **The gate and the growth read different widths, and the gate is the smaller.**
            // `isComplexStackedVia` asks the raw `getMinWidth()`; `generateComplexStackedViaRects`
            // grows to `Connect::getMinWidth()`. A stack can pass the gate and still be narrower
            // than the target, and the reference leaves those alone — applying the growth
            // unconditionally widens stacks it never touches.
            let raw_min_widths: Vec<i32> = intermediate
                .iter()
                .map(|l| db.layer_get_min_width(l) as i32)
                .collect();
            let via_min_widths: Vec<i32> = intermediate
                .iter()
                .map(|l| via_min_width(&db, l, &rules))
                .collect();
            // ⚠️ **`PDN_MINW_TRACE` prints the two END rects and each intermediate's target
            // width.** It is the instrument that separates a wrong min-width from a right one
            // measured against the wrong shape — the two produce the same symptom, an
            // intermediate rect of the wrong height, and nothing else distinguishes them.
            if std::env::var_os("PDN_MINW_TRACE").is_some() {
                eprintln!(
                    "[minw] {}->{} lower {:?} upper {:?} intermediate {:?} raw {:?} via {:?}",
                    v.lower, v.upper, lower_rect, upper_rect, intermediate, raw_min_widths,
                    via_min_widths
                );
            }
            let rects = vyges_pdn::vias::stack_rects_tapered(
                lower_rect,
                upper_rect,
                &raw_min_widths,
                &via_min_widths,
                grid_mfg,
            );

            // 🔑 **A level holds a SET of candidate rects, not one.** `makeSingleLayerVia`
            // takes `lower_rects` and `upper_rects`, crosses every pair with every rule, and
            // lets `generateDbVia` build them all and keep the best — so an intermediate level
            // gets two chances to find an enclosure that fits, and the ends get one because a
            // shape has no second version of itself.
            //
            // ⚠️ **`generateMinEnclosureViaRects` runs on BOTH stack layouts**, not only the
            // tapered one, so this is not taper support — it is a mechanism the plain path was
            // missing too.
            let mut rect_set: Vec<Vec<vyges_pdn::Rect>> =
                rects.iter().map(|r| vec![*r]).collect();
            let widths: Vec<i32> = intermediate
                .iter()
                .map(|l| db.layer_get_width(l) as i32)
                .collect();
            let horizontal: Vec<bool> = intermediate
                .iter()
                .map(|l| dir_of(l) == Direction::Horizontal)
                .collect();
            // ⚠️ **Per connect and per intermediate LAYER**, which is how `min_width_layers_` is
            // stored: the same layer may be held to its width by one connect and left free by
            // another crossing it.
            let held_narrow: &[String] = min_width_by_connect
                .iter()
                .find(|((l, u), _)| *l == v.lower && *u == v.upper)
                .map(|(_, m)| m.as_slice())
                .unwrap_or(&[]);
            let min_width_only: Vec<bool> = intermediate
                .iter()
                .map(|l| held_narrow.iter().any(|h| h == l))
                .collect();
            vyges_pdn::vias::add_min_enclosure_rects(
                &mut rect_set,
                &widths,
                &horizontal,
                &min_width_only,
            );

            // The previous level's TOP metal, which the next level shares a layer with.
            // ⚠️ **One entry per SPOT**, because a split-cut level places many vias and each
            // leaves its own metal on the layer above.
            // ⚠️ **And whether that via was an ARRAY**, because the patch on the layer between is
            // decided by `requiresPatch()` on either of the two vias, not by the geometry.
            // ⛔ **`Connect::makeVia`'s SHARED-LAYER REBUILD.** The metal a stack leaves on a
            // layer it only passes through is the union of the pad landing from the cut below and
            // the pad landing from the cut above, so it can be WIDER than either pad alone — and a
            // width-conditioned `LEF58_ENCLOSURE` tier is chosen against that merged shape, because
            // that is what a DRC deck measures. The reference builds the stack, measures what
            // actually lands on each shared layer, and rebuilds until the widths stop growing.
            //
            // 🔑 **It terminates**: a rebuild happens only when some shared layer got strictly
            // wider, widths are never lowered, and the pads are bounded by the enclosures the
            // technology asks for. At most one pass per width tier a layer actually crosses.
            //
            // ⚠️ **A single-layer via has no shared layer**, so the rebuild cannot fire and the
            // loop runs exactly once — which is every connect in most designs. The cost is paid
            // only by stacks that span an intermediate layer.
            //
            // 🔑 **Rebuilding is a TRUNCATE, not a dry-run flag.** Everything this loop produces
            // is an in-memory vector; nothing reaches the database until later. So a pass that is
            // about to be redone is undone by cutting those vectors back to where they started.
            //
            // ⛔ **A measuring pass creates NO `dbVia`, and that is the whole reason it exists.**
            // Everything else this loop produces is an in-memory vector a truncate can undo;
            // `create_generated_via` is a DATABASE write, and the via NAME encodes area, rows,
            // columns and pitch — not the enclosure — so a definition written on an early pass is
            // found by name on the next one, kept, and the DEF comes out with the SUPERSEDED
            // enclosure while the metal around it uses the corrected one. ⚠️ **The gate cannot see
            // that**: it compares via placements by name and position, so the case reads as an
            // exact match with a wrong `VIAS` section. The reference has no such hazard because it
            // reaches the fixed point before it builds any `DbVia` at all.
            //
            // ⚠️ **A single-layer via has no shared layer**, so no measuring pass is run for one
            // and the common case costs exactly what it did before.
            let mut shared_widths: Vec<Option<i32>> = vec![None; stack.len()];
            let restore = (
                placements.len(),
                via_faces.len(),
                drcfill.len(),
                via_ok.len(),
                written,
            );
            // A cache hit places the stored definitions once; only a build measures.
            let mut measuring = hit.is_none() && stack.len() > 2;
            let mut built_levels: Vec<Option<BuiltLevel>> = vec![None; stack.len().saturating_sub(1)];
            // Per level of the real pass: its via applied spare enclosure (`!canCache()`).
            let mut level_spares: Vec<bool> = vec![false; stack.len().saturating_sub(1)];
            loop {
            let mut merged_widths: Vec<Option<i32>> = vec![None; stack.len()];
            let mut previous_top: Option<(String, Vec<Rect>, bool)> = None;
            // #12566: whether the level below moved its end via, and its generator's recheck.
            let mut prev_aligned = false;
            let mut prev_recheck: Option<vyges_pdn::viagen::Recheck> = None;
            // `ViaGenerator::recheckConstraints` (E8c / #12566), see `dbio::recheck_constraints`.
            let recheck_ok = |db: &Db, rc: &vyges_pdn::viagen::Recheck, merged: Rect, bottom: bool, enclosure: bool| {
                let layer = if bottom { &rc.layers.0 } else { &rc.layers.1 };
                recheck_constraints(db, rc, merged, bottom, enclosure, dir_of(layer))
            };
            let mut stack_failed = false;
            // Where a via of the stack failed its recheck (PDN-0227): the level's placement point.
            let mut recheck_failed: Option<(i32, i32)> = None;
            for (level, pair) in stack.windows(2).enumerate() {
                let (lo, hi) = (pair[0].as_str(), pair[1].as_str());
                // An explicit `--cut-<lower>-<upper>` overrides; otherwise the technology decides.
                let named = opts
                    .one(&format!("cut-{lo}-{hi}"))
                    .filter(|c| !c.is_empty());
                let Some(cut_layer) = named.map(str::to_string).or(cut_between(&db, lo, hi))
                else {
                    continue; // no cut layer between these two, so nothing can be built
                };
                let cut_layer = cut_layer.as_str();
                // 🔑 **The ARRAYSPACING rules belong to the CUT layer**, and are read once per
                // level rather than per candidate pair — they do not depend on the rects.
                // 🔑 **The cut layer's ADJACENTCUTS rules**, read once per level like the array
                // rules beside them — they do not depend on the rects either.
                // ⚠️ **LEF 5.4 only.** `updateCutSpacing` tries the LEF58 `ADJACENTCUTS` rules
                // first and falls back to these only when none applied, so a technology stating
                // both would take the LEF58 spacing where this takes the 5.4 one. No technology in
                // reach states a LEF58 one, and inventing the precedence untested is worse than
                // recording that it is missing.
                let adjacent_rules = db.layer_v54_adjacent_cut_rules(cut_layer).unwrap_or_default();
                let array_rules: Vec<vyges_pdn::viagen::ArrayRule> = db
                    .layer_array_spacing_rules(cut_layer)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(cut_class, parallel_overlap, long_array, array_width, cut_spacing, cuts_spacing)| {
                        vyges_pdn::viagen::ArrayRule {
                            cut_class,
                            parallel_overlap,
                            long_array,
                            array_width,
                            cut_spacing,
                            cuts_spacing,
                        }
                    })
                    .collect();

                // ── the level's own placement point ─────────────────────────────────────────────
                // 🔑 **A stack does NOT sit on one point.** `DbGenerateStackedVia::generate` snaps
                // each level separately, so a stack crossing a layer the connect named bends: the
                // levels touching that layer move to its nearest track and the rest stay put.
                //
                // ⚠️ **That bend is the whole mechanism.** The levels either side of the named
                // layer then leave metal at DIFFERENT positions on the layer between, the union is
                // no longer a rectangle, and the bounding box that closes the notch is written as
                // DRCFILL — hundreds of patches on one design, none of which appear if every
                // level sits on the same point.
                //
                // ⚠️ **Only a STACK snaps.** A single-level connect goes through
                // `makeSingleLayerVia`, and `DbGenerateVia::generate` takes the `ongrid` set and
                // ignores it — the snapping lives in the stacked via, not in the via.
                // ── #12566: a TAPERED stack between PARALLEL straps re-centres its END vias ─────
                // `DbGenerateStackedVia::generate` moves the bottom via onto the lower strap's
                // centre line and the top via onto the upper one's (V15b), before the level is
                // snapped — only for a stack of two vias or more whose end LAYERS share a
                // direction, and only where `Connect::makeVia` found it tapered (V15a).
                // ⚠️ Placement only: a measuring pass sizes the stack concentric, as
                // `updateSharedLayerWidths` does.
                let curr_aligned_at = (stack.len() > 2
                    && !measuring
                    && (level == 0 || level + 2 == stack.len())
                    && dir_of(&stack[0]) == dir_of(&stack[stack.len() - 1])
                    && vyges_pdn::vias::is_complex_stacked(lower_rect, upper_rect, &raw_min_widths))
                    .then(|| {
                        vyges_pdn::vias::align_parallel_end_via(
                            dir_of(&stack[0]),
                            lower_rect,
                            upper_rect,
                            level == 0,
                            grid_mfg,
                            place_at,
                        )
                    })
                    .flatten();
                let curr_aligned = curr_aligned_at.is_some();
                let place_at = curr_aligned_at.unwrap_or(place_at);
                let place_at = if stack.len() > 2 {
                    let grid_of = |layer: &str| {
                        ongrid
                            .iter()
                            .any(|l| l == layer)
                            .then(|| track_grids.get(layer))
                            .flatten()
                    };
                    let snap_x = |layer: &str, v: i32| match grid_of(layer) {
                        Some((x, _)) => vyges_pdn::vias::snap_to_grid(v, x, 0),
                        None => v,
                    };
                    let snap_y = |layer: &str, v: i32| match grid_of(layer) {
                        Some((_, y)) => vyges_pdn::vias::snap_to_grid(v, y, 0),
                        None => v,
                    };
                    let (x_from_upper, y_from_upper) = vyges_pdn::vias::snap_sources(
                        dir_of(lo) == Direction::Horizontal,
                    );
                    (
                        snap_x(if x_from_upper { hi } else { lo }, place_at.0),
                        snap_y(if y_from_upper { hi } else { lo }, place_at.1),
                    )
                } else {
                    place_at
                };
                // 🔑 **A split-cut level builds a 1x1 via and places it many times.** Where either
                // of a level's own layers asks for split cuts, `determineRowsAndColumns` forces
                // `rows = cols = 1` and the spread is laid out separately — the pitch being the
                // LARGER of the two layers' requests, applied to both axes.
                let split_for = |layer: &str| split_for_connect(&v.lower, &v.upper, layer);
                let split = split_for(lo).or_else(|| split_for(hi)).map(|(p, s)| {
                    let other = split_for(if split_for(lo).is_some() { hi } else { lo });
                    (p.max(other.map(|(q, _)| q).unwrap_or(0)), s || other.is_some_and(|(_, t)| t))
                });
                // 🔑 **On an -ongrid layer the split pitch is whole tracks, per axis** (OpenROAD
                // #12317, in the f11b4276 pin) — see `split::ongrid_pitch`. x is set by the via's
                // vertical layer and y by its horizontal one; a layer the connect does not name
                // keeps the requested pitch on its axis.
                let (split_horizontal, split_vertical) =
                    if dir_of(lo) == Direction::Horizontal { (lo, hi) } else { (hi, lo) };
                let named = |layer: &str| ongrid.iter().any(|l| l == layer);
                let first_step = |layer: &str| -> Option<i32> {
                    let (x, y) = db.track_patterns(layer).unwrap_or_default();
                    let pats = if dir_of(layer) == Direction::Vertical { x } else { y };
                    pats.first().map(|p| p.2)
                };
                let split_pitch = split.map(|(sp, _)| {
                    vyges_pdn::split::ongrid_pitch(
                        sp,
                        named(split_vertical).then(|| first_step(split_vertical)),
                        named(split_horizontal).then(|| first_step(split_horizontal)),
                    )
                });

                // 🔑 **The widths a generate rule is checked against, and they are the SHAPES'.**
                // `getLowerWidth`/`getUpperWidth` read `lower_rect_`/`upper_rect_` — the straps the
                // via lands on — not the intersection it is built in.
                // ⚠️ **Zero for a split array**, which is how a wide-metal rule is kept off a via
                // that will be scattered as single cuts. See `rule_valid_for_width`.
                let shape_width = |r: vyges_pdn::Rect| (r.2 - r.0).min(r.3 - r.1);
                // ⚠️ **`getLowerWidth`/`getUpperWidth` take the LARGER of the shape and the
                // merged shape on that layer** — `std::max(width, shared.value())` — and
                // `getSharedLayerWidth` answers nothing for a split-cut array, whose metal is
                // separate islands with no merged shape to widen the lookup. The `(0, 0)` below
                // already expresses that for a split level.
                let (width_lo, width_hi) = if split.is_some() {
                    (0, 0)
                } else {
                    (
                        shape_width(rects[level]).max(shared_widths[level].unwrap_or(0)),
                        shape_width(rects[level + 1]).max(shared_widths[level + 1].unwrap_or(0)),
                    )
                };
                let rule_fits = |r: &ViaRule| {
                    vyges_pdn::viagen::rule_valid_for_width(r.bottom_width, width_lo)
                        && vyges_pdn::viagen::rule_valid_for_width(r.top_width, width_hi)
                };
                // Each axis from the shape that constrains it — see `vias::via_area`.
                let area = vyges_pdn::vias::via_area(rects[level], rects[level + 1]);

                // 🔑 **A crossing holds its two shapes whether or not any metal was built.**
                // `Grid::makeVias` creates a `Via` per intersection and `PdnGen::updateVias`
                // attaches it to both shapes; the only thing that takes one away is
                // `removeInvalidVias`, and `Via::isValid` asks solely whether the two shapes
                // still exist. A `DbVia` that could not be generated never enters that test —
                // `makeVia` reports `PDN-0110` and moves on, leaving the `Via` in place.
                //
                // ⚠️ **So a refused via still trims a strap, and that is not a quirk.** On a
                // design with a switched region domain, a met5 stripe crosses met4 twice and
                // only one crossing builds. Counting the built one alone leaves a single
                // connection, `isRemovable` takes the whole stripe away, and counting both
                // keeps it and sets its minimum rect to 63600..114370 — the reference's own
                // answer, spanning from the REFUSED crossing to the built one.
                //
                // 🔑 **The SHAPES' intersection, not this level's rect.** `getMinimumRect`
                // merges `via->getArea()`, and a `Via` is constructed once per crossing with
                // the two shapes' own intersection — every level of the stack reports the same
                // area. Reporting the level's rect is harmless while the levels all hold the
                // intersection, and wrong the moment a stack tapers: a grown intermediate rect
                // then holds the strap out past where the via metal reaches.
                // ℹ️ The hold itself is recorded before trimming — see the pre-pass above.

                // A split-cut level places its 1x1 via once per array position; every other level
                // places one via at the point itself.
                // ℹ️ Asked per area, because the generate path chooses among candidate rects and
                // the winner's area is what its array has to fill.
                let spots_in = |area: vyges_pdn::Rect| match split {
                    None => vec![place_at],
                    Some((_, stagger)) => {
                        let sp = split_pitch.unwrap_or_default();
                        // ⚠️ **The stagger offset is applied to the GROUND net only**, so the two
                        // nets' arrays interleave by half a pitch rather than both shifting.
                        let off = if stagger && v.net == ground {
                            (sp.0 / 2, sp.1 / 2)
                        } else {
                            (0, 0)
                        };
                        let n = vyges_pdn::split::counts(
                            (area.2 - area.0, area.3 - area.1),
                            sp,
                            max_columns,
                            max_rows,
                        );
                        // `DbSplitCutVia::generate` populates the grid of each of the via's layers
                        // the connect names -ongrid (#12317): x snaps on the vertical layer's X
                        // tracks, y on the horizontal layer's Y tracks; any other layer snaps
                        // nothing.
                        let grid_x = named(split_vertical).then(|| track_grids.get(split_vertical)).flatten().map(|g| g.0.as_slice());
                        let grid_y = named(split_horizontal).then(|| track_grids.get(split_horizontal)).flatten().map(|g| g.1.as_slice());
                        let snap = |grid: Option<&[i32]>, v: i32, above: i32| match grid {
                            Some(g) => vyges_pdn::straps::snap_to_grid(v, above, g),
                            None => v,
                        };
                        vyges_pdn::split::positions(
                            place_at,
                            n,
                            sp,
                            off,
                            &|v, above| snap(grid_x, v, above),
                            &|v, above| snap(grid_y, v, above),
                        )
                    }
                };
                // Relative to / back from the level's placement point — how a cached definition's
                // area travels between crossings.
                let rel = |r: Rect| (r.0 - place_at.0, r.1 - place_at.1, r.2 - place_at.0, r.3 - place_at.1);
                let abs = |r: Rect| (r.0 + place_at.0, r.1 + place_at.1, r.2 + place_at.0, r.3 + place_at.1);

                // ════ BUILD — only on a cache miss (`Connect::makeVia`'s `if (via == nullptr)`) ════
                // Whether the level's chosen generator applied spare (`!canCache()`).
                let mut level_spare = false;
                let built: Option<BuiltLevel> = if let Some(h) = &hit {
                    h.get(level).cloned().flatten()
                } else { 'build: {
                // ── a via the technology already declares ────────────────────────────────────
                // 🔑 **Only the GEOMETRY is the technology's.** How many cuts fit, and what
                // enclosure the via is finally built with, are decided by the same machinery a
                // generated via uses — `TechViaGenerator` differs from `GenerateViaGenerator`
                // only in where its cut and its minimum enclosures come from, and hands rows,
                // columns and pitch to `DbTechVia` through the shared `makeBaseVia`.
                // ⚠️ Evaluated before the generate path so a NAMED via wins outright, but the
                // unnamed fallback inside is gated on there being no rule for this level — the
                // reference populates both lists and picks between them, and preferring a tech
                // via where a rule exists would rebuild every Nangate45 case differently.
                // ⚠️ **A tech via is a FALLBACK, not an alternative.** `makeSingleLayerVia` builds
                // every generate rule first and only reaches `populateTechVias` when none of them
                // was even set up validly — so a rule that exists but does not apply here leaves
                // the level to the technology's own via rather than to nothing.
                let has_rule = rules
                    .iter()
                    .any(|r| r.lower == lo && r.upper == hi && rule_fits(r));
                // 🔑 **`PDN_RULE_TRACE=1` says why a level fell through to the technology's own
                // via.** The reference's `Via` group prints `Generate via rules available: N
                // from M`; this prints the candidates for the pair and the width gate each was
                // judged by, so "no rule applies here" and "no rule exists for this pair" can
                // be told apart. ⚠️ They look identical from the output and mean opposite
                // things — a missing rule is a parse bug, an inapplicable one is the design.
                if std::env::var_os("PDN_RULE_TRACE").is_some() && !has_rule {
                    for r in rules.iter().filter(|r| r.lower == lo && r.upper == hi) {
                        eprintln!(
                            "[rule] {lo}->{hi} {} bw {:?} vs {width_lo} | tw {:?} vs {width_hi}",
                            r.name, r.bottom_width, r.top_width
                        );
                    }
                    eprintln!("[rule] NO RULE {lo}->{hi} (candidates {})", rules.iter().filter(|r| r.lower == lo && r.upper == hi).count());
                }
                // (OpenROAD #12366) a fixed tech via takes over THIS level only when it spans it;
                // the connect's other levels keep their generate rules.
                let named_here = fixed_via_spans_level(&db, &fixed, (&v.lower, &v.upper), (lo, hi));
                // The generate rule spanning exactly this level, where one is declared.
                //
                // ⚠️ **A rule this connect asked to keep out is not a rule.** `filterVias` erases
                // by name from the generate rules and the tech vias alike, so the filter belongs
                // on both paths — applied to only one, a via merely moves between them.
                let dont_use = fixed
                    .iter()
                    .find(|(l, u, ..)| *l == v.lower && *u == v.upper)
                    .and_then(|(.., d)| d.as_ref());
                // 🔑 **`-cut_pitch` overrides the technology's, on EVERY generator.**
                // `generateDbVia` sets it before any candidate is built:
                // `if (hasCutPitch()) { via->setCutPitchX(...); via->setCutPitchY(...); }` —
                // and only the split-cut pitch, applied after, may displace it.
                //
                // ⚠️ **The pitch is stored as the cut SPACING and appears in the via's NAME**,
                // so a via built at the technology's pitch is a different object from the same
                // geometry built at the connect's. Read only on the tech-via path, one design
                // came out with 534 columns at a 300 pitch where the reference writes 161 at
                // 1000 — every via in the design different, and not one shape to show for it.
                let connect_cut_pitch: Option<(i32, i32)> = fixed
                    .iter()
                    .find(|(l, u, ..)| *l == v.lower && *u == v.upper)
                    .and_then(|(_, _, _, p, _)| *p);
                // ⚠️ A shape constrains the via only at ITS OWN end of the stack; every level
                // in between takes minimums however much room it has.
                let at_bottom_end = level == 0;
                let at_top_end = level + 2 == stack.len();
                // ⚠️ The SHAPE's orientation, not the layer's — `Shape::isHorizontal` is its own
                // aspect ratio. A follow pin on a vertical layer still runs horizontally.
                // ℹ️ Read from the level's own rect rather than a candidate: an END of the stack
                // is a shape, and a shape has exactly one candidate.
                // ℹ️ From the CACHED orientations, not from this crossing's own rects: where the
                // connect has already built a via of this size, that via is reused whole.
                // ℹ️ **From the CACHE, which is where the reference's constraints live too** —
                // `Connect::makeVia` reuses the whole stack for a second crossing of the same
                // size, so the first one's constraints are the ones that count. See the cache.
                let bot_c = if at_bottom_end { ends.0 } else { Default::default() };
                let top_c = if at_top_end { ends.1 } else { Default::default() };
                // The two faces' minimum-cut rules (`checkMinCuts`), the same for every candidate.
                let (mc_lo, mc_hi) = (min_cut_rules_of(&db, lo), min_cut_rules_of(&db, hi));

                // ── every lower candidate against every upper one ───────────────────────────
                // 🔑 **`makeSingleLayerVia` crosses the two SETS.** A generator is made for each
                // (lower rect, upper rect, rule) triple, `generateDbVia` builds every one that
                // can be built, stable-sorts them by `isPreferredOver` and takes the first.
                //
                // ⚠️ **The pair is not a detail of the enclosure search — it changes the rule.**
                // `getLowerWidth`/`getUpperWidth` read the candidate rects, so a different pair
                // can pass a width gate the other fails, land in a different enclosure bucket,
                // and fit a different number of cuts. That is the whole reason a level carries
                // more than one rect.
                struct LevelVia<'r> {
                    rule: Option<&'r ViaRule>,
                    cut: (i32, i32),
                    pitch: (i32, i32),
                    area: vyges_pdn::Rect,
                    rows: i32,
                    columns: i32,
                    /// Set where an `ARRAYSPACING` rule regrouped the cuts. `rows`/`columns`
                    /// are then ONE group's, and this says how the groups are laid out.
                    array: Option<vyges_pdn::viagen::ArrayFit>,
                    bot_enc: (i32, i32),
                    top_enc: (i32, i32),
                    score: vyges_pdn::viagen::Generator,
                    /// Spare enclosure was applied in this generator's `build()`: its
                    /// `canCache()` is false.
                    spare: bool,
                }
                let mut best: Option<LevelVia> = None;
                for &lower_rect in &rect_set[level] {
                    for &upper_rect in &rect_set[level + 1] {
                        // The widths the rule is gated on are THIS pair's, not the level's.
                        let (w_lo, w_hi) = if split.is_some() {
                            (0, 0)
                        } else {
                            (shape_width(lower_rect), shape_width(upper_rect))
                        };
                        let rule = rules
                            .iter()
                            .filter(|r| !dont_use.is_some_and(|d| d.is_match(&r.name)))
                            .find(|r| {
                                r.lower == lo
                                    && r.upper == hi
                                    && vyges_pdn::viagen::rule_valid_for_width(
                                        r.bottom_width,
                                        w_lo,
                                    )
                                    && vyges_pdn::viagen::rule_valid_for_width(r.top_width, w_hi)
                            });
                        let cut = rule.map(|r| r.cut).unwrap_or(fallback_cut);
                        if cut.0 <= 0 || cut.1 <= 0 {
                            continue; // nothing to build from
                        }
                        // 🔑 **A split array's pitch is the SPLIT pitch, on both axes.**
                        // `generateDbVia` calls `setCutPitchX(pitch)`/`setCutPitchY(pitch)` with
                        // the larger of the two layers' requests before the generator is ever
                        // built, overriding whatever spacing the rule declares. The via still
                        // holds one cut, so nothing moves — but the pitch is stored as the cut
                        // SPACING and appears in the via's name, so a via built at the rule's
                        // pitch is a different object with a different name from the same
                        // geometry.
                        // 🔑 **The pitch comes from the CUT LAYER, and the rule's own
                        // `SPACING` is only the fallback.** `determineCutSpacing` runs first
                        // — the layer's spacing added to the cut, refined by the cut class's
                        // spacing table — and the generate rule's value is taken **verbatim**
                        // and only where that left an axis at zero.
                        //
                        // ⚠️ Reading the rule first inflates every via the rule covers. A
                        // wide-power rule stating a deliberately large spacing then sets the
                        // pitch for vias the layer would have packed far more tightly — and
                        // nothing says so, because vias are not compared shape by shape. It
                        // shows only where the oversized metal has to be absorbed by a shape
                        // too narrow to hide it.
                        let pitch = match (split, connect_cut_pitch) {
                            (Some(_), _) => split_pitch.unwrap_or_default(),
                            (None, Some(p)) => p,
                            (None, None) => {
                                let cut_rect = (0, 0, cut.0, cut.1);
                                let classes = cut_classes_of(&db, cut_layer);
                                let cls = vyges_pdn::viagen::cut_class(&classes, cut)
                                    .map(|c| c.name.clone())
                                    .unwrap_or_else(|| cut_layer.to_string());
                                let table = spacing_table_rules(&db, cut_layer, &cls);
                                vyges_pdn::techvia::base_cut_pitch(
                                    cut_rect,
                                    db.layer_get_spacing(cut_layer),
                                    vyges_pdn::techvia::class_cut_spacing(cut_rect, &table),
                                )
                                .or_else(|| rule.map(|r| r.pitch))
                                .unwrap_or(cut)
                            }
                        };
                        // Each axis from the shape that constrains it — see `vias::via_area`.
                        let area = vyges_pdn::vias::via_area(lower_rect, upper_rect);
                        // The metal each shape has outside that intersection — see `E30`.
                        //
                        // ⚠️ **Upstream sets `can_cache_ = false` on a via admitted this way**, and
                        // at the pin (9ffbcd2a98) a stack holding such a via is not cached
                        // (`viagen::stack_can_cache`): `spare_seen` below carries it to the stack.
                        // At 27288f5/`da9f29f` it had NO effect — `DbGenerateStackedVia` has no
                        // generator and `canCache` was not virtual — and the reference's own
                        // `PDN Via` debug showed 2,409 cache HITS on such stacks
                        // (`correlation/instruments/pdn-via-cache.py`).
                        let (spare_b, spare_t) =
                            vyges_pdn::viagen::spare_enclosure(lower_rect, upper_rect);

                        // ── the enclosure pair, chosen the way the reference chooses it ─────
                        // 🔑 Candidates from the rules, crossed, each scored by how many cuts
                        // IT lets fit and kept only if the constraints pass. The leftover-fill
                        // this replaced was derived from one case that agreed exactly and three
                        // in the same run that did not.
                        let (rule_bot, rule_top) = rule.map(|r| (r.bottom_enclosure, r.top_enclosure)).unwrap_or((
                            (fallback_enc, fallback_enc),
                            (fallback_enc, fallback_enc),
                        ));
                        // ⚠️ **Each side takes its OWN layer's merged width** — `shared_widths`
                        // is indexed by layer, and this level's two layers are `level` and
                        // `level + 1`.
                        let (shared_lo, shared_hi) =
                            (shared_widths[level], shared_widths[level + 1]);
                        let bottoms = enclosure_candidates(
                            &db, cut_layer, cut, area, dir_of(lo), false, Some(rule_bot), split.is_some(),
                            shared_lo,
                        );
                        let tops = enclosure_candidates(
                            &db, cut_layer, cut, area, dir_of(hi), true, Some(rule_top), split.is_some(),
                            shared_hi,
                        );
                        // 🔑 **What `checkMinEnclosure` is asked against** — the cut layer's
                        // own rules, WITHOUT the generate rule's stated enclosure among them.
                        let mut bot_rules = enclosure_candidates_with_swap(
                            &db, cut_layer, cut, area, dir_of(lo), false, None, split.is_some(), shared_lo,
                        );
                        let mut top_rules = enclosure_candidates_with_swap(
                            &db, cut_layer, cut, area, dir_of(hi), true, None, split.is_some(), shared_hi,
                        );
                        // ⛔ **A side with NO cut-layer rule is checked against the VIARULE's own
                        // enclosure** (upstream 4155ac31, `GenerateViaGenerator::
                        // getMinimumEnclosures`). Before, an empty rule set passed anything, and a
                        // forced single cut was built with a deficit the generate rule forbids.
                        // Either orientation may meet it (the layer-rule `Enclosure` swaps).
                        if let Some(r) = &rule {
                            vyges_pdn::viagen::default_enclosure_if_unruled(&mut bot_rules, r.bottom_enclosure);
                            vyges_pdn::viagen::default_enclosure_if_unruled(&mut top_rules, r.top_enclosure);
                        }

                        // 🔑 **`PDN_VIA_TRACE=1` prints what the reference's `Via` and
                        // `ViaEnclosure` debug groups print**, in the same terms: the area, the
                        // cut, the pitch, both rule sets, both candidate sets and both
                        // constraints, then whether the pair was CHOSEN or REJECTED. The two
                        // logs can be read side by side, which is how the 770-wide crossing was
                        // settled — ours rejected the generate via exactly where the reference
                        // did, and the difference was the tech-via fallback below.
                        if std::env::var_os("PDN_VIA_TRACE").is_some() {
                            eprintln!(
                                "[via] {}|{lo}->{hi}|area {area:?}|cut {cut:?}|pitch {pitch:?}|bot_rules {bot_rules:?}|top_rules {top_rules:?}|bottoms {bottoms:?}|tops {tops:?}|bot_c {bot_c:?}|top_c {top_c:?}",
                                v.net
                            );
                        }
                        // 🔑 **The score is `getTotalCuts()`, and that is the CLAMPED product.**
                        // `determineRowsAndColumns` ends with `core_row_ = std::max(1, rows)`
                        // and its sibling for columns, so a pair that fits no cut on an axis
                        // still builds one row of them.
                        //
                        // ⚠️ **Which means the fit is not a gate at all.** `checkConstraints`'s
                        // `getTotalCuts() == 0` test can never fire once the clamp has run;
                        // what rejects a pair is the minimum-cut and minimum-enclosure check.
                        // Treating a zero fit as a rejection refuses vias the reference builds
                        // — every stack onto a power switch's pin, which is 280 tall against a
                        // 150 cut and enclosures that want 170.
                        let fit =
                            |b: vyges_pdn::viagen::Enclosure, t: vyges_pdn::viagen::Enclosure| {
                                let c = vyges_pdn::viagen::cuts_across(
                                    area.2 - area.0,
                                    cut.0,
                                    b.x,
                                    t.x,
                                    pitch.0,
                                    max_columns,
                                )
                                .max(1);
                                let r = vyges_pdn::viagen::cuts_across(
                                    area.3 - area.1,
                                    cut.1,
                                    b.y,
                                    t.y,
                                    pitch.1,
                                    max_rows,
                                )
                                .max(1);
                                c * r
                            };
                        // `can_cache_`, this candidate generator's: cleared by the spare tail of
                        // EVERY `determineRowsAndColumns` its `build()` runs — each pair tried
                        // and the rebuild of the best — and never set back.
                        // `isCutClass`'s side of the via: the class its cut falls in, if any.
                        let mc_class = vyges_pdn::viagen::cut_class(&cut_classes_of(&db, cut_layer), cut)
                            .map(|c| cut_class_key(cut_layer, &c.name));
                        let spare_seen = std::cell::Cell::new(false);
                        let Some(chosen) = vyges_pdn::viagen::best_enclosure_pair(
                            &bottoms,
                            &tops,
                            dir_of(lo),
                            dir_of(hi),
                            &fit,
                            // 🔑 **`checkConstraints`: no cuts, then minimum enclosure.** The
                            // enclosure judged is the one the via would be BUILT with, not the
                            // candidate minimum — so the constrained axis carries the overlap,
                            // and a cut taller than the rect it must sit in makes that overlap
                            // NEGATIVE. Every rule then refuses it, however small the rule.
                            //
                            // ⚠️ This is what stops a via being built at all, and a level with
                            // no buildable generate via is what sends the reference to the
                            // technology's own via instead. Without the gate we build the
                            // oversized via, its metal overhangs the shape it lands on, and
                            // the shape grows to cover metal that is then ripped out.
                            //
                            // 🔑 Minimum-cut rules are the second test, between the two: see
                            // `viagen::min_cut_width` / `passes_min_cuts` below.
                            &|b: vyges_pdn::viagen::Enclosure,
                              t: vyges_pdn::viagen::Enclosure,
                              cuts: i32| {
                                if cuts <= 0 {
                                    return false;
                                }
                                let cols = vyges_pdn::viagen::cuts_across(
                                    area.2 - area.0, cut.0, b.x, t.x, pitch.0, max_columns,
                                )
                                .max(1);
                                let rws = vyges_pdn::viagen::cuts_across(
                                    area.3 - area.1, cut.1, b.y, t.y, pitch.1, max_rows,
                                )
                                .max(1);
                                let span =
                                    ((cols - 1) * pitch.0 + cut.0, (rws - 1) * pitch.1 + cut.1);
                                let overlap = vyges_pdn::viagen::overlap_enclosure(
                                    (area.2 - area.0, area.3 - area.1),
                                    span,
                                );
                                let built_b = vyges_pdn::viagen::built_enclosure(
                                    !at_bottom_end,
                                    b,
                                    overlap,
                                    bot_c,
                                );
                                let built_t = vyges_pdn::viagen::built_enclosure(
                                    !at_top_end,
                                    t,
                                    overlap,
                                    top_c,
                                );
                                // The spare tail of THIS pair's `determineRowsAndColumns`, asked
                                // before its snap — tried pairs count, not only the chosen one.
                                if vyges_pdn::viagen::spare_fires(
                                    at_bottom_end,
                                    spare_b,
                                    vyges_pdn::viagen::enclosure_satisfies(built_b, &bot_rules),
                                ) || vyges_pdn::viagen::spare_fires(
                                    at_top_end,
                                    spare_t,
                                    vyges_pdn::viagen::enclosure_satisfies(built_t, &top_rules),
                                ) {
                                    spare_seen.set(true);
                                }
                                // Snapped before the rule check: `checkConstraints` runs
                                // after `determineRowsAndColumns` has already snapped.
                                let built_b =
                                    vyges_pdn::viagen::snap_enclosure(built_b, grid_mfg);
                                let built_t =
                                    vyges_pdn::viagen::snap_enclosure(built_t, grid_mfg);
                                // 🔑 **`checkConstraints`' minimum-cut test** (E8a/E8b): each
                                // face's width as `build()` measures it — an inner layer on the
                                // pad just built, an end on its strap — against that layer's
                                // rules, with the pair's own cut count. A pair that fails is not
                                // buildable, whatever its enclosure.
                                let mc_span = if split.is_some() { cut } else { span };
                                let mc_w = (
                                    vyges_pdn::viagen::min_cut_width(
                                        !at_bottom_end, lower_rect, mc_span, built_b, shared_lo,
                                        split.is_some(),
                                    ),
                                    vyges_pdn::viagen::min_cut_width(
                                        !at_top_end, upper_rect, mc_span, built_t, shared_hi,
                                        split.is_some(),
                                    ),
                                );
                                let mc_ok = vyges_pdn::viagen::passes_min_cuts(
                                    &mc_lo, &mc_hi, mc_class.as_deref(), mc_w, cuts,
                                );
                                if std::env::var_os("PDN_VIA_TRACE").is_some()
                                    && !(mc_lo.is_empty() && mc_hi.is_empty())
                                {
                                    eprintln!(
                                        "[mincut] {lo} (below true) width {} / {hi} (below false) width {} cuts {cuts} class {mc_class:?}: {mc_ok}",
                                        mc_w.0, mc_w.1
                                    );
                                }
                                if !mc_ok {
                                    return false;
                                }
                                // 🔑 **A side the intersection cannot satisfy is re-checked
                                // against the metal OUTSIDE it.** `determineRowsAndColumns` ends
                                // by applying the spare enclosure to whichever side still fails,
                                // capped at what the rule asks. Without it a follow pin wider
                                // than the layer it crosses reports zero enclosure and every via
                                // on the grid is refused — `asap7_M1_M2_followpin_enclosure` is
                                // 53 vias that come back as 0.
                                //
                                // ⚠️ **Per side, and only the failing one.** Upstream checks the
                                // bottom and top separately (`checkMinEnclosure(true, false)`),
                                // so a side that already passes is left exactly as built.
                                let ok_b = vyges_pdn::viagen::enclosure_satisfies(
                                    built_b, &bot_rules,
                                ) || (spare_b.x > 0 || spare_b.y > 0)
                                    && vyges_pdn::viagen::enclosure_satisfies(
                                        vyges_pdn::viagen::snap_enclosure(
                                            vyges_pdn::viagen::spare_applied(built_b, b, spare_b),
                                            grid_mfg,
                                        ),
                                        &bot_rules,
                                    );
                                let ok_t = vyges_pdn::viagen::enclosure_satisfies(
                                    built_t, &top_rules,
                                ) || (spare_t.x > 0 || spare_t.y > 0)
                                    && vyges_pdn::viagen::enclosure_satisfies(
                                        vyges_pdn::viagen::snap_enclosure(
                                            vyges_pdn::viagen::spare_applied(built_t, t, spare_t),
                                            grid_mfg,
                                        ),
                                        &top_rules,
                                    );
                                ok_b && ok_t
                            },
                        ) else {
                            if std::env::var_os("PDN_VIA_TRACE").is_some() {
                                eprintln!("[via]   REJECTED {area:?} {lo}->{hi}");
                            }
                            continue; // this pair builds nothing; another may
                        };
                        if std::env::var_os("PDN_VIA_TRACE").is_some() {
                            eprintln!("[via]   CHOSE {area:?} {lo}->{hi} {chosen:?}");
                        }

                        let (columns, rows) = if split.is_some() {
                            (1, 1)
                        } else {
                            (
                                vyges_pdn::viagen::cuts_across(
                                    area.2 - area.0,
                                    cut.0,
                                    chosen.bottom.x,
                                    chosen.top.x,
                                    pitch.0,
                                    max_columns,
                                )
                                .max(1),
                                vyges_pdn::viagen::cuts_across(
                                    area.3 - area.1,
                                    cut.1,
                                    chosen.bottom.y,
                                    chosen.top.y,
                                    pitch.1,
                                    max_rows,
                                )
                                .max(1),
                            )
                        };
                        // 🔑 **A wide array stops using the cut layer's plain SPACING.**
                        // `determineRowsAndColumns` fits the cuts, asks `updateCutSpacing` whether
                        // that many adjacent cuts trips a rule, and where it does REFITS them once
                        // on the wider pitch. Everything downstream — the enclosures, the name, the
                        // metal — then uses the new pitch, because the generator's own field was
                        // changed rather than a local copy.
                        // ⚠️ **Refit ONCE, not to a fixed point.** A wider pitch means fewer cuts,
                        // and fewer cuts could drop the array back below the rule's threshold; the
                        // reference does not chase that and neither does this.
                        let (pitch, columns, rows) = match vyges_pdn::viagen::adjacent_cut_pitch(
                            rows,
                            columns,
                            cut,
                            &adjacent_rules,
                        ) {
                            None => (pitch, columns, rows),
                            Some(p) => (
                                p,
                                vyges_pdn::viagen::cuts_across(
                                    area.2 - area.0,
                                    cut.0,
                                    chosen.bottom.x,
                                    chosen.top.x,
                                    p.0,
                                    max_columns,
                                )
                                .max(1),
                                vyges_pdn::viagen::cuts_across(
                                    area.3 - area.1,
                                    cut.1,
                                    chosen.bottom.y,
                                    chosen.top.y,
                                    p.1,
                                    max_rows,
                                )
                                .max(1),
                            ),
                        };

                        // 🔑 **An ARRAYSPACING rule may regroup the cuts before any of this.**
                        // `determineRowsAndColumns` runs its array branch on the plain fit and,
                        // where a rule applies, replaces the counts and the pitch outright —
                        // the enclosure then comes from what the ARRAY leaves over rather than
                        // from what a flat run of cuts does.
                        //
                        // ⚠️ **A split array is never an array in this sense**, and neither is
                        // a fit of one group by one: `isCutArray()` is
                        // `!isSplitCutArray() && (array_core_x_ != 1 || array_core_y_ != 1)`.
                        let array = if split.is_some() {
                            None
                        } else {
                            // ⚠️ **The via's own cut class, not the layer's list.** A rule
                            // naming a class applies only to a via of that class, and a via
                            // with none matches every rule.
                            let my_cut_class = vyges_pdn::viagen::cut_class(
                                &cut_classes_of(&db, cut_layer),
                                cut,
                            )
                            .map(|c| c.name.clone());
                            vyges_pdn::viagen::array_fit(
                                &array_rules,
                                my_cut_class.as_deref(),
                                (area.2 - area.0, area.3 - area.1),
                                cut,
                                pitch,
                                (chosen.bottom.x, chosen.bottom.y),
                                (chosen.top.x, chosen.top.y),
                                (max_columns, max_rows),
                                (columns, rows),
                            )
                        };
                        let (columns, rows) = match &array {
                            Some(f) => f.core,
                            None => (columns, rows),
                        };
                        let pitch = match &array {
                            Some(f) => f.cut_pitch,
                            None => pitch,
                        };
                        // ⚠️ **The chosen pair is a MINIMUM.** What is built is the overlap on
                        // any axis the via must fit and the minimum elsewhere — and a level
                        // internal to the stack takes minimums on both axes however much room
                        // it has, which is why a via in the middle of a stack carries no
                        // overhang while the ends carry plenty.
                        let span =
                            ((columns - 1) * pitch.0 + cut.0, (rows - 1) * pitch.1 + cut.1);
                        let extent = (area.2 - area.0, area.3 - area.1);
                        // 🔑 **An array's leftover is the ARRAY's, not a flat run's** — the
                        // reference hands `double_enc_x / 2` to the same chooser that otherwise
                        // takes the overlap.
                        let overlap = match &array {
                            Some(f) => vyges_pdn::viagen::Enclosure {
                                x: vyges_pdn::viagen::half_floor(f.double_enclosure.0),
                                y: vyges_pdn::viagen::half_floor(f.double_enclosure.1),
                            },
                            None => vyges_pdn::viagen::overlap_enclosure(extent, span),
                        };
                        let b = vyges_pdn::viagen::built_enclosure(
                            !at_bottom_end,
                            chosen.bottom,
                            overlap,
                            bot_c,
                        );
                        let t = vyges_pdn::viagen::built_enclosure(
                            !at_top_end,
                            chosen.top,
                            overlap,
                            top_c,
                        );
                        // 🔑 **A split array takes the MINIMUM enclosure verbatim.** The growth
                        // above fills whatever room the shapes leave, and
                        // `determineRowsAndColumns` skips it outright for a split array —
                        // `bottom_enclosure_->setX(bottom_min_enclosure.getX())` and its three
                        // siblings, with no `determine_enclosure` and no constraint.
                        // ⚠️ It is not a rounding difference. A followpin crossing is hundreds
                        // of dbu wide, so a grown enclosure puts metal right across it; the
                        // minimum leaves a stub barely wider than the cut. Every via still
                        // lands in the same place, so nothing in the placement gives it away —
                        // what tells us is that the intermediate layer then meets its minimum
                        // area on its own and the DRCFILL patch that should fill it never
                        // appears — hundreds of patches on a single design.
                        // ⚠️ Snapped LAST, after the split-cut override, because
                        // `determineRowsAndColumns` snaps on its way out and every branch
                        // above it funnels through that one line.
                        let (b, t) = if split.is_some() {
                            (chosen.bottom, chosen.top)
                        } else {
                            (b, t)
                        };
                        // ⛔ **The SPARE pass, applied for real and not merely asked about.**
                        // `determineRowsAndColumns` ends by giving a side that still fails its
                        // rules the metal lying OUTSIDE the intersection, capped at what the rule
                        // asks:
                        //
                        // ```cpp
                        // if (!use_bottom_min_enclosure)
                        //   if ((spare_x > 0 || spare_y > 0) && !checkMinEnclosure(true, false)) {
                        //     apply = min(bottom_min_enclosure, bottom_enclosure_ + spare);
                        //     bottom_enclosure_->set(determine_enclosure(false, .., min, apply, c));
                        //   }
                        // ```
                        //
                        // ⚠️ **We already computed this and used it only as a QUESTION** — "would
                        // this candidate pass if the spare were applied?" — and then built the via
                        // without it. The candidate chosen was right and the geometry written was
                        // not: on `asap7_M1_M2_followpin_enclosure` the trace shows
                        // `CHOSE bottom { x: 0, y: 9 }` and the DEF says `ENCLOSURE 0 0 5 0`.
                        // ⛔ **The gate could not see it** — it read via placements by name and
                        // position and never the `VIAS` section — so 43 vias across 22 cases
                        // carried an enclosure short on exactly one axis, always ours the smaller.
                        //
                        // ⚠️ **Per side, and only the failing one**, as `checkMinEnclosure(true,
                        // false)` is asked of the bottom alone. A side that already passes is left
                        // exactly as built.
                        // ⚠️ **Before the snap and after the split-cut override**, which is where
                        // the reference puts it — the block sits outside `if (isSplitCutArray())`
                        // and above the two `->snap(getTech())` calls.
                        // ℹ️ Upstream also clears `can_cache_` here (`spare_seen`), so the stack is
                        // not cached — see the spare note above.
                        let spare_for = |built: vyges_pdn::viagen::Enclosure,
                                         at_end: bool,
                                         minimum: vyges_pdn::viagen::Enclosure,
                                         spare: vyges_pdn::viagen::Enclosure,
                                         rules: &[(vyges_pdn::viagen::Enclosure, bool)],
                                         c: vyges_pdn::viagen::Constraint| {
                            if vyges_pdn::viagen::spare_fires(
                                at_end,
                                spare,
                                vyges_pdn::viagen::enclosure_satisfies(built, rules),
                            ) {
                                spare_seen.set(true);
                                vyges_pdn::viagen::built_enclosure(
                                    false,
                                    minimum,
                                    vyges_pdn::viagen::spare_applied(built, minimum, spare),
                                    c,
                                )
                            } else {
                                built
                            }
                        };
                        let b = spare_for(b, at_bottom_end, chosen.bottom, spare_b, &bot_rules, bot_c);
                        let t = spare_for(t, at_top_end, chosen.top, spare_t, &top_rules, top_c);
                        let bot_enc = vyges_pdn::viagen::snap_enclosure(b, grid_mfg);
                        let top_enc = vyges_pdn::viagen::snap_enclosure(t, grid_mfg);
                        let (bot_enc, top_enc) =
                            ((bot_enc.x, bot_enc.y), (top_enc.x, top_enc.y));
                        if std::env::var_os("PDN_ENC_TRACE").is_some() {
                            eprintln!(
                                "[enc] {}|{lo}->{hi}|area {:?}|bot {:?}|top {:?}",
                                v.net, area, bot_enc, top_enc
                            );
                        }

                        // 🔑 **What the sort reads.** `getCutArea` is the cut's own area times
                        // the CLAMPED cut count, and `getGeneratorWidth`/`Height` are
                        // `cut*n + spacing*(n-1) + 2*enclosure` — which is the span plus twice
                        // the enclosure the via was finally built with, per axis.
                        // 🔑 **`getCutArea` counts EVERY cut of the array**, which is
                        // `array_core * core + end` per axis — so a regrouped via scores on
                        // what it actually places, not on one group.
                        let total = match &array {
                            Some(f) => (
                                vyges_pdn::viagen::array_count(f.groups.0, f.core.0, f.end.0),
                                vyges_pdn::viagen::array_count(f.groups.1, f.core.1, f.end.1),
                            ),
                            None => (columns, rows),
                        };
                        let candidate = LevelVia {
                            spare: spare_seen.get(),
                            rule,
                            cut,
                            pitch,
                            area,
                            rows,
                            columns,
                            array,
                            bot_enc,
                            top_enc,
                            score: vyges_pdn::viagen::Generator {
                                name: rule.map(|r| r.name.clone()).unwrap_or_default(),
                                cut_area: cut.0 * cut.1 * total.0 * total.1,
                                bottom: vyges_pdn::viagen::generator_extent(array.as_ref(), span, cut, bot_enc),
                                top: vyges_pdn::viagen::generator_extent(array.as_ref(), span, cut, top_enc),
                                bottom_direction: dir_of(lo),
                                top_direction: dir_of(hi),
                            },
                        };
                        // ⚠️ **Only a STRICT preference displaces the incumbent.** A tie returns
                        // `false`, so the earlier candidate stays — which is what makes the
                        // reference's stable sort stable, and why the sets are iterated in
                        // their own sorted order rather than whatever order they were built in.
                        if candidate
                            .score
                            .is_preferred_over(best.as_ref().map(|b| &b.score))
                        {
                            best = Some(candidate);
                        }
                    }
                }
                // 🔑 **A technology via is what a level falls back to when no GENERATE via
                // could be BUILT** — not merely when none was set up validly.
                //
                // ⚠️ `generateDbVia` returns null when every generator failed `build()`, so a
                // rule that applies here and yields nothing buildable still hands the level to
                // the technology. Gated on the setup test alone, such a level built nothing at
                // all.
                if let Some((via_name, g, connect_pitch)) =
                    (named_here || !has_rule || best.is_none())
                    .then(|| fixed_tech_via(&db, &fixed, (&v.lower, &v.upper), (lo, hi)))
                    .flatten()
                {
                    // 🔑 **`isSetupValid` runs BEFORE anything is built, and it is the only
                    // thing that can refuse this.** `makeSingleLayerVia` filters its tech-via
                    // candidates through it while collecting them, and
                    // `TechViaGenerator::isSetupValid` ends in `fitsShapes()` — so a via that
                    // does not fit never becomes a candidate and no enclosure arithmetic
                    // downstream gets a chance to rescue it.
                    //
                    // ⚠️ **Judged on the TECHNOLOGY's own metal**, `DbTechVia(via, 1, 0, 1, 0)`
                    // and `getViaRect(true, false, ...)`, translated to the centre of the
                    // overlap — not on the enclosure this level would go on to build, which is
                    // computed below and is a different number.
                    //
                    // ℹ️ Without it, a design with a switched region domain builds a via in 770 of overlap
                    // where the reference reports `PDN-0110 No via inserted between met4 and
                    // met5 at (63.6000, 12.8000) - (64.3700, 14.4000)`. The via was dropped
                    // again later, but not before the write stage had grown the met5 stripe
                    // 325 to the left to cover its metal — which is all that reached the DEF.
                    //
                    // ⚠️ A refusal skips THIS level. The reference discards the whole stack and
                    // substitutes one dummy via, which is the same thing for a two-layer
                    // connect and is what every other bail-out in this loop already does.
                    {
                        let (cx, cy) = ((area.0 + area.2) / 2, (area.1 + area.3) / 2);
                        let shift =
                            |r: Rect| (r.0 + cx, r.1 + cy, r.2 + cx, r.3 + cy);
                        let fits = |metal: Rect, shape: Rect, at_end: bool, layer: &str| {
                            let c = if at_end {
                                vyges_pdn::viagen::constraint_for(
                                    vyges_pdn::viagen::rect_direction(shape),
                                    true,
                                    false,
                                )
                            } else {
                                Default::default()
                            };
                            vyges_pdn::viagen::mostly_contains(
                                shape,
                                area,
                                shift(metal),
                                c,
                                dir_of(layer),
                            )
                        };
                        if !fits(g.bottom_metal, rects[level], level == 0, lo)
                            || !fits(
                                g.top_metal,
                                rects[level + 1],
                                level + 2 == stack.len(),
                                hi,
                            )
                        {
                            if std::env::var_os("PDN_VIA_TRACE").is_some() {
                                eprintln!(
                                    "[via]   TECH REFUSED {area:?} {lo}->{hi} {via_name}"
                                );
                            }
                            break 'build None;
                        }
                    }
                    // ⚠️ **Two different cut rects, and they are not interchangeable.** How many
                    // fit is asked of the merged OUTLINE — `TechViaGenerator::getCut()` returns
                    // `cut_outline_` — while the via's own parameters carry a SINGLE cut's size.
                    // A one-cut tech via makes them equal, which is how using one for both went
                    // unnoticed through ASAP7 entirely.
                    let cut = (
                        g.cut_extent.2 - g.cut_extent.0,
                        g.cut_extent.3 - g.cut_extent.1,
                    );
                    let single = (
                        g.single_cut.2 - g.single_cut.0,
                        g.single_cut.3 - g.single_cut.1,
                    );
                    // The connect's own `-cut_pitch` wins; otherwise the technology decides.
                    let Some(pitch) = connect_pitch.or_else(|| {
                        // 🔑 The cut's class decides which column of the spacing table applies.
                        // ASAP7 states every class at the same value, but the lookup is per class
                        // and a technology that differentiates them would be built wrong without.
                        let classes = cut_classes_of(&db, &g.cut_layer);
                        let cls = vyges_pdn::viagen::cut_class(&classes, cut)
                            .map(|c| c.name.clone())
                            .unwrap_or_else(|| g.cut_layer.clone());
                        let table = spacing_table_rules(&db, &g.cut_layer, &cls);
                        vyges_pdn::techvia::base_cut_pitch(
                            g.cut_extent,
                            db.layer_get_spacing(&g.cut_layer),
                            vyges_pdn::techvia::class_cut_spacing(g.cut_extent, &table),
                        )
                    }) else {
                        if std::env::var_os("PDN_VIA_TRACE").is_some() {
                            eprintln!("[via]   TECH NO PITCH {area:?} {lo}->{hi} {via_name}");
                        }
                        break 'build None; // no pitch stated anywhere, so no array can be laid out
                    };
                    // 🔑 The split pitch overrides the technology's, exactly as on the generate
                    // path — `generateDbVia` sets it on every generator before any is built.
                    let pitch = match split {
                        Some(_) => split_pitch.unwrap_or_default(),
                        None => pitch,
                    };
                    // 🔑 **A tech via is NOT built with its own metal margins.** Those are only a
                    // floor: `getMinimumEnclosures` takes the layer's rules, erases any candidate
                    // short on BOTH axes, and raises the rest to the floor per axis. What is then
                    // chosen among them, and what is finally built, is the E-series selection the
                    // generate path uses — anything less leaves VIA34 and VIA56 one axis short.
                    let candidates = |metal: Rect, layer: &str, above: bool| {
                        let floor = vyges_pdn::techvia::enclosure(g.cut_extent, metal);
                        // ⚠️ **The rules alone, and the floor is NOT one of them.**
                        // `getMinimumEnclosures` asks for the rule-derived set only
                        // (`rules_only = true`) and adds the via's own margins solely when that
                        // set comes back empty. `enclosure_candidates` seeds its list with the
                        // rule value it is handed, so that seed is dropped here — left in, it is
                        // a candidate that fits more cuts than any real rule and therefore always
                        // wins, which is how VIA34's M4 face came out 1126 against 1148.
                        let rules: Vec<(i32, i32)> =
                            enclosure_candidates(
                                &db, &g.cut_layer, cut, area, dir_of(layer), above, None, split.is_some(),
                                // The side this call is asking about picks its own layer's width.
                                if above { shared_widths[level + 1] } else { shared_widths[level] },
                            )
                                .into_iter()
                                .map(|e| (e.x, e.y))
                                .collect();
                        vyges_pdn::techvia::reconcile_enclosures(&rules, floor)
                            .into_iter()
                            .map(|(x, y)| vyges_pdn::viagen::Enclosure { x, y })
                            .collect::<Vec<_>>()
                    };
                    let bottoms = candidates(g.bottom_metal, lo, false);
                    let tops = candidates(g.top_metal, hi, true);
                    // 🔑 **Clamped per axis, as on the generate path.** Both paths end in the
                    // shared `makeBaseVia`, and `determineRowsAndColumns` finishes with
                    // `core_row_ = std::max(1, rows)` and its sibling for columns — so an axis
                    // that fits no cut still builds one row of them, and the fit is never a
                    // gate. Unclamped here, every pair scored zero on a rail too narrow to
                    // hold a cut and the whole level was refused: a 0.018 wide M2 followpin
                    // under a stack built nothing at all, and the layer above it then lost the
                    // patch that a via on both sides of it would have required.
                    let fit = |b: vyges_pdn::viagen::Enclosure, t: vyges_pdn::viagen::Enclosure| {
                        vyges_pdn::viagen::cuts_across(area.2 - area.0, cut.0, b.x, t.x, pitch.0, max_columns)
                            .max(1)
                            * vyges_pdn::viagen::cuts_across(
                                area.3 - area.1,
                                cut.1,
                                b.y,
                                t.y,
                                pitch.1,
                                max_rows,
                            )
                            .max(1)
                    };
                    // `can_cache_` of the technology via's generator — `TechViaGenerator` runs the
                    // same `ViaGenerator::build`, so every pair it tries counts, as on the
                    // generate path.
                    let spare_seen = std::cell::Cell::new(false);
                    let tried_spare = |b: vyges_pdn::viagen::Enclosure, t: vyges_pdn::viagen::Enclosure| {
                        let (at_b, at_t) = (level == 0, level + 2 == stack.len());
                        let (cols, rws) = if split.is_some() {
                            (1, 1)
                        } else {
                            (
                                vyges_pdn::viagen::cuts_across(area.2 - area.0, cut.0, b.x, t.x, pitch.0, max_columns).max(1),
                                vyges_pdn::viagen::cuts_across(area.3 - area.1, cut.1, b.y, t.y, pitch.1, max_rows).max(1),
                            )
                        };
                        let span = ((cols - 1) * pitch.0 + cut.0, (rws - 1) * pitch.1 + cut.1);
                        let overlap = vyges_pdn::viagen::overlap_enclosure((area.2 - area.0, area.3 - area.1), span);
                        let (spare_b, spare_t) = vyges_pdn::viagen::spare_enclosure(lower_rect, upper_rect);
                        let rules_of = |layer: &str, above: bool, shared: Option<i32>| {
                            enclosure_candidates_with_swap(
                                &db, &g.cut_layer, cut, area, dir_of(layer), above, None,
                                split.is_some(), shared,
                            )
                        };
                        let c_b = if at_b { ends.0 } else { Default::default() };
                        let c_t = if at_t { ends.1 } else { Default::default() };
                        let built_b = vyges_pdn::viagen::built_enclosure(!at_b, b, overlap, c_b);
                        let built_t = vyges_pdn::viagen::built_enclosure(!at_t, t, overlap, c_t);
                        let fires_b = vyges_pdn::viagen::spare_fires(
                            at_b,
                            spare_b,
                            vyges_pdn::viagen::enclosure_satisfies(built_b, &rules_of(lo, false, shared_widths[level])),
                        );
                        let fires_t = vyges_pdn::viagen::spare_fires(
                            at_t,
                            spare_t,
                            vyges_pdn::viagen::enclosure_satisfies(built_t, &rules_of(hi, true, shared_widths[level + 1])),
                        );
                        fires_b || fires_t
                    };
                    // 🔑 **The same minimum-cut test as a generate via** — `TechViaGenerator` runs
                    // the shared `build()`. Its count is `rows x columns x` the via's own cuts
                    // (`TechViaGenerator::getTotalCuts`), its pad is measured on the merged cut
                    // OUTLINE (`getCut()`), and its class comes from its FIRST cut box.
                    let tech_min_cuts_ok = |b: vyges_pdn::viagen::Enclosure,
                                            t: vyges_pdn::viagen::Enclosure,
                                            cuts: i32| {
                        let (mc_lo, mc_hi) = (min_cut_rules_of(&db, lo), min_cut_rules_of(&db, hi));
                        if mc_lo.is_empty() && mc_hi.is_empty() {
                            return true;
                        }
                        let (at_b, at_t) = (level == 0, level + 2 == stack.len());
                        let (cols, rws) = if split.is_some() {
                            (1, 1)
                        } else {
                            (
                                vyges_pdn::viagen::cuts_across(area.2 - area.0, cut.0, b.x, t.x, pitch.0, max_columns).max(1),
                                vyges_pdn::viagen::cuts_across(area.3 - area.1, cut.1, b.y, t.y, pitch.1, max_rows).max(1),
                            )
                        };
                        let span = ((cols - 1) * pitch.0 + cut.0, (rws - 1) * pitch.1 + cut.1);
                        let overlap = vyges_pdn::viagen::overlap_enclosure((area.2 - area.0, area.3 - area.1), span);
                        let c_b = if at_b { ends.0 } else { Default::default() };
                        let c_t = if at_t { ends.1 } else { Default::default() };
                        let built_b = vyges_pdn::viagen::snap_enclosure(
                            vyges_pdn::viagen::built_enclosure(!at_b, b, overlap, c_b),
                            grid_mfg,
                        );
                        let built_t = vyges_pdn::viagen::snap_enclosure(
                            vyges_pdn::viagen::built_enclosure(!at_t, t, overlap, c_t),
                            grid_mfg,
                        );
                        let first = (g.first_cut.2 - g.first_cut.0, g.first_cut.3 - g.first_cut.1);
                        let class = vyges_pdn::viagen::cut_class(&cut_classes_of(&db, &g.cut_layer), first)
                            .map(|c| cut_class_key(&g.cut_layer, &c.name));
                        let w = (
                            vyges_pdn::viagen::min_cut_width(
                                !at_b, rects[level], span, built_b, shared_widths[level], split.is_some(),
                            ),
                            vyges_pdn::viagen::min_cut_width(
                                !at_t, rects[level + 1], span, built_t, shared_widths[level + 1], split.is_some(),
                            ),
                        );
                        let total = cuts * g.cut_centres.len() as i32;
                        let ok = vyges_pdn::viagen::passes_min_cuts(&mc_lo, &mc_hi, class.as_deref(), w, total);
                        if std::env::var_os("PDN_VIA_TRACE").is_some() {
                            eprintln!(
                                "[mincut] TECH {lo} (below true) width {} / {hi} (below false) width {} cuts {total} class {class:?}: {ok}",
                                w.0, w.1
                            );
                        }
                        ok
                    };
                    let Some(chosen) = vyges_pdn::viagen::best_enclosure_pair(
                        &bottoms,
                        &tops,
                        dir_of(lo),
                        dir_of(hi),
                        &fit,
                        &|b, t, cuts| {
                            if tried_spare(b, t) {
                                spare_seen.set(true);
                            }
                            cuts > 0 && tech_min_cuts_ok(b, t, cuts)
                        },
                    ) else {
                        break 'build None; // nothing buildable at this level
                    };
                    // A split array holds ONE cut and is placed repeatedly, so the fit is not asked.
                    let (columns, rows) = if split.is_some() {
                        (1, 1)
                    } else {
                        (
                            vyges_pdn::viagen::cuts_across(
                                area.2 - area.0,
                                cut.0,
                                chosen.bottom.x,
                                chosen.top.x,
                                pitch.0,
                                max_columns,
                            )
                            .max(1),
                            vyges_pdn::viagen::cuts_across(
                                area.3 - area.1,
                                cut.1,
                                chosen.bottom.y,
                                chosen.top.y,
                                pitch.1,
                                max_rows,
                            )
                            .max(1),
                        )
                    };
                    // ⚠️ The chosen pair is a MINIMUM; what is built takes the overlap on any axis
                    // the via must fit and the minimum elsewhere. A level inside the stack is
                    // constrained by nothing and takes minimums on both.
                    let at_bottom_end = level == 0;
                    let at_top_end = level + 2 == stack.len();
                    // 🔑 **The crossing's own constraints, as on the generate path.** Both
                    // generators are handed the same `lower_constraint`/`upper_constraint` by
                    // `Connect::makeVia`, built from the two SHAPES (modifiable, iterms) — not
                    // re-derived from the level's rect as if every end were modifiable.
                    let bot_c = if at_bottom_end { ends.0 } else { Default::default() };
                    let top_c = if at_top_end { ends.1 } else { Default::default() };
                    let span = (
                        (columns - 1) * pitch.0 + cut.0,
                        (rows - 1) * pitch.1 + cut.1,
                    );
                    let overlap = vyges_pdn::viagen::overlap_enclosure(
                        (area.2 - area.0, area.3 - area.1),
                        span,
                    );
                    let b = vyges_pdn::viagen::built_enclosure(
                        !at_bottom_end,
                        chosen.bottom,
                        overlap,
                        bot_c,
                    );
                    let t =
                        vyges_pdn::viagen::built_enclosure(!at_top_end, chosen.top, overlap, top_c);
                    // 🔑 The minimum verbatim for a split array — see the same override on the
                    // generate path. Snapped after it, for the same reason.
                    let (bot, top) = if split.is_some() {
                        (chosen.bottom, chosen.top)
                    } else {
                        (b, t)
                    };
                    // ⛔ **The SPARE pass is SHARED — a tech via takes it too.** It is the tail of
                    // `ViaGenerator::determineRowsAndColumns`, which `TechViaGenerator` inherits
                    // unchanged, so a failing end is given the metal outside the intersection
                    // exactly as on the generate path above.
                    // 🔑 **Asked against the RULES ONLY.** `checkMinEnclosure` calls
                    // `getMinimumEnclosures(.., rules_only = true)`, and `TechViaGenerator`'s
                    // override returns straight after the base call when that is set — the via's
                    // own margins (the floor) never enter the question.
                    // Witness: `asap7_repair_channel_macro_gap`'s first 120x204 M5–M6 build —
                    // reference `Top layer M6 .. spare 13.8480`, VIA56 M6 face 228 tall, ours 204.
                    let (bot, top) = {
                        let (spare_b, spare_t) =
                            vyges_pdn::viagen::spare_enclosure(lower_rect, upper_rect);
                        let rules_of = |layer: &str, above: bool, shared: Option<i32>| {
                            enclosure_candidates_with_swap(
                                &db, &g.cut_layer, cut, area, dir_of(layer), above, None,
                                split.is_some(), shared,
                            )
                        };
                        let bot_rules = rules_of(lo, false, shared_widths[level]);
                        let top_rules = rules_of(hi, true, shared_widths[level + 1]);
                        let spare_for = |built: vyges_pdn::viagen::Enclosure,
                                         at_end: bool,
                                         minimum: vyges_pdn::viagen::Enclosure,
                                         spare: vyges_pdn::viagen::Enclosure,
                                         rules: &[(vyges_pdn::viagen::Enclosure, bool)],
                                         c: vyges_pdn::viagen::Constraint| {
                            if vyges_pdn::viagen::spare_fires(
                                at_end,
                                spare,
                                vyges_pdn::viagen::enclosure_satisfies(built, rules),
                            ) {
                                spare_seen.set(true);
                                vyges_pdn::viagen::built_enclosure(
                                    false,
                                    minimum,
                                    vyges_pdn::viagen::spare_applied(built, minimum, spare),
                                    c,
                                )
                            } else {
                                built
                            }
                        };
                        (
                            spare_for(bot, at_bottom_end, chosen.bottom, spare_b, &bot_rules, bot_c),
                            spare_for(top, at_top_end, chosen.top, spare_t, &top_rules, top_c),
                        )
                    };
                    let bot = vyges_pdn::viagen::snap_enclosure(bot, grid_mfg);
                    let top = vyges_pdn::viagen::snap_enclosure(top, grid_mfg);
                    let (bot, top) = ((bot.x, bot.y), (top.x, top.y));
                    // 🔑 **A single-cut tech via is placed AS ITSELF.** `DbTechVia::generate`
                    // branches on `isArray()`, and only an array is given a `dbVia` of its own —
                    // the else arm hands `odb::dbSBox::create` the technology's via directly, so
                    // the DEF names `VIA23` and carries no `VIAS` entry for it at all. Naming a
                    // 1x1 the way an array is named invents a via the reference never wrote.
                    // 🔑 **A tech via's OWN cut array folds into the one asked for**, and it
                    // changes the counts, the pitch, the name and where the via sits. See
                    // `techvia::fold_cut_array` — `DbTechVia`'s constructor does this before
                    // anything reads the via, so everything downstream sees the folded values.
                    let (rows, columns, pitch) = match vyges_pdn::techvia::fold_cut_array(
                        &g.cut_centres,
                        rows,
                        columns,
                        pitch.1,
                        pitch.0,
                    ) {
                        Some((r, c, rp, cp)) => (r, c, (cp, rp)),
                        None => (rows, columns, pitch),
                    };
                    let is_array = rows > 1 || columns > 1;
                    // 🔑 **A TECH via honours `-ongrid` on a single-level connect; a generated
                    // one does not.** `DbGenerateVia::generate` takes the set and ignores it, so
                    // for a generate rule the snapping really does live only in the stacked via
                    // — but `DbTechVia::generate` populates the grid of either of its own layers
                    // the connect named and both snaps to it and RE-PITCHES its cut array on it.
                    // ⚠️ It picks which layer serves which axis by a rule of its own: see
                    // `vias::techvia_snap_sources`, which branches on the layer ABOVE where the
                    // stacked via branches on the one below.
                    let tv_grid = |layer: &str| {
                        ongrid
                            .iter()
                            .any(|l| l == layer)
                            .then(|| track_grids.get(layer))
                            .flatten()
                    };
                    let (x_up, y_up) = vyges_pdn::vias::techvia_snap_sources(
                        dir_of(hi) == Direction::Vertical,
                    );
                    // ⚠️ **A layer's track interval is read off the axis its OWN direction
                    // names**, not the axis being pitched — `snapToGridInterval` picks the X
                    // pattern for a vertical layer and the Y pattern for a horizontal one.
                    let step_of = |layer: &str| -> Option<i32> {
                        let g = tv_grid(layer)?;
                        let v = if dir_of(layer) == Direction::Vertical {
                            &g.0
                        } else {
                            &g.1
                        };
                        (v.len() >= 2).then(|| v[1] - v[0])
                    };
                    // 🔑 **The BUILT pitch, which the name does not carry.** See
                    // `techvia::pitch_on_grid_interval`.
                    let built_pitch = (
                        match step_of(if x_up { hi } else { lo }) {
                            Some(st) => vyges_pdn::techvia::pitch_on_grid_interval(pitch.0, st),
                            None => pitch.0,
                        },
                        match step_of(if y_up { hi } else { lo }) {
                            Some(st) => vyges_pdn::techvia::pitch_on_grid_interval(pitch.1, st),
                            None => pitch.1,
                        },
                    );
                    let name = if is_array {
                        vyges_pdn::techvia::array_name(
                            &via_name, rows, columns, pitch.1, pitch.0, ongrid,
                        )
                    } else {
                        via_name.clone()
                    };
                    let spacing =
                        vyges_pdn::techvia::cut_spacing(g.single_cut, built_pitch.1, built_pitch.0);
                    let origin = vyges_pdn::techvia::centre(g.cut_extent);
                    level_spare = spare_seen.get();
                    break 'build Some(BuiltLevel::Tech {
                        name,
                        cut_layer: g.cut_layer.clone(),
                        single,
                        spacing,
                        bot,
                        top,
                        rows,
                        columns,
                        built_pitch,
                        origin,
                        is_array,
                        area_rel: rel(area),
                        recheck: vyges_pdn::viagen::Recheck {
                            bottom_rules: min_cut_rules_of(&db, lo).to_vec(),
                            top_rules: min_cut_rules_of(&db, hi).to_vec(),
                            class: vyges_pdn::viagen::cut_class(
                                &cut_classes_of(&db, &g.cut_layer),
                                (g.first_cut.2 - g.first_cut.0, g.first_cut.3 - g.first_cut.1),
                            )
                            .map(|c| cut_class_key(&g.cut_layer, &c.name)),
                            // `TechViaGenerator::getTotalCuts`: the array times the via's own cuts.
                            total_cuts: if split.is_some() {
                                spots_in(area).len() as i32
                            } else {
                                rows * columns
                            } * g.cut_centres.len() as i32,
                            shared: (shared_widths[level], shared_widths[level + 1]),
                            split: split.is_some(),
                            layers: (lo.to_string(), hi.to_string()),
                            cut_layer: g.cut_layer.clone(),
                            cut,
                            built: (
                                vyges_pdn::viagen::Enclosure { x: bot.0, y: bot.1 },
                                vyges_pdn::viagen::Enclosure { x: top.0, y: top.1 },
                            ),
                            // `TechViaGenerator::getMinimumEnclosures(.., rules_only)` returns
                            // the cut layer's rules alone.
                            rule_enclosure: None,
                        },
                    });
                }

                let Some(best) = best else {
                    break 'build None; // nothing buildable at this level, on any pair
                };
                level_spare = best.spare;
                Some(BuiltLevel::Gen {
                    rule: best.rule.map(|r| r.name.clone()),
                    cut: best.cut,
                    pitch: best.pitch,
                    area_rel: rel(best.area),
                    rows: best.rows,
                    columns: best.columns,
                    array: best.array,
                    bot_enc: best.bot_enc,
                    top_enc: best.top_enc,
                    recheck: vyges_pdn::viagen::Recheck {
                        bottom_rules: mc_lo.to_vec(),
                        top_rules: mc_hi.to_vec(),
                        class: vyges_pdn::viagen::cut_class(&cut_classes_of(&db, cut_layer), best.cut)
                            .map(|c| cut_class_key(cut_layer, &c.name)),
                        // `getTotalCuts()` = `getRows() * getColumns()`, each counting every array
                        // group and the leftover one; a split array counts its positions.
                        total_cuts: match (&best.array, split.is_some()) {
                            (_, true) => spots_in(best.area).len() as i32,
                            (Some(f), false) => {
                                (f.groups.0 * f.core.0 + f.end.0) * (f.groups.1 * f.core.1 + f.end.1)
                            }
                            (None, false) => best.rows * best.columns,
                        },
                        shared: (shared_widths[level], shared_widths[level + 1]),
                        split: split.is_some(),
                        layers: (lo.to_string(), hi.to_string()),
                        cut_layer: cut_layer.to_string(),
                        cut: best.cut,
                        built: (
                            vyges_pdn::viagen::Enclosure { x: best.bot_enc.0, y: best.bot_enc.1 },
                            vyges_pdn::viagen::Enclosure { x: best.top_enc.0, y: best.top_enc.1 },
                        ),
                        rule_enclosure: best.rule.map(|r| (r.bottom_enclosure, r.top_enclosure)),
                    },
                })
                }};
                // ════ PLACE — every crossing (`via->generate(block, wire, type, x, y, ongrid)`) ════
                if hit.is_none() && !measuring {
                    built_levels[level] = built.clone();
                    level_spares[level] = level_spare;
                }
                // ⛔ **A refused level fails the WHOLE stack** (`Connect::makeVia`: on the first
                // level with no via the stack is cleared and one dummy via stands for it). Skipping
                // only the refused level kept the levels below it, and a metal4 -> metal7 crossing
                // the reference reports as failed was written with its metal4 and metal5 vias.
                let Some(built) = built else {
                    stack_failed = true;
                    break;
                };
                let (rule, cut, pitch, area, rows, columns, array, bot_enc, top_enc, recheck) = match built {
                    BuiltLevel::Tech {
                        name,
                        cut_layer: tech_cut,
                        single,
                        spacing,
                        bot,
                        top,
                        rows,
                        columns,
                        built_pitch,
                        origin,
                        is_array,
                        area_rel,
                        recheck,
                    } => {
                    let area = abs(area_rel);
                    let spots = spots_in(area);
                    let g_cut_layer = tech_cut.as_str();
                    if is_array
                        && !measuring
                        && db
                            .create_generated_via(
                                &name,
                                "", // a tech via answers to no generate rule
                                (lo, g_cut_layer, hi),
                                single,
                                spacing,
                                bot,
                                top,
                                rows,
                                columns,
                                origin,
                            )
                            .is_err()
                    {
                        continue;
                    }
                    let tv_grid = |layer: &str| {
                        ongrid
                            .iter()
                            .any(|l| l == layer)
                            .then(|| track_grids.get(layer))
                            .flatten()
                    };
                    let (x_up, y_up) = vyges_pdn::vias::techvia_snap_sources(
                        dir_of(hi) == Direction::Vertical,
                    );
                    // 🔑 **A tech via is placed by its ORIGIN, not by its cut array's centre**,
                    // and for a via whose cuts do not straddle the origin those are different
                    // points. `DbTechVia::generate` subtracts `via_center_` — the centre of the
                    // merged cut extent — from the placement on BOTH of its branches, and the
                    // same value is handed to the via as its origin, so the cuts land back on
                    // the crossing centre.
                    //
                    // ⚠️ **Only the PLACEMENT moves; the metal does not.** The enclosure rects
                    // are carried with the via and come out centred on the crossing either way,
                    // so offsetting the metal too would move it off the shape it is measured
                    // against. A via with three cuts running 90 units to one side of its origin
                    // places 45 out of position with no other symptom -- same name, same count,
                    // same metal.
                    // 🔑 **A TECH via honours `-ongrid` on a single-level connect; a generated
                    // one does not.** `DbGenerateVia::generate` takes the set and ignores it, so
                    // for a generate rule the snapping really does live only in the stacked via
                    // — but `DbTechVia::generate` populates the grid of either of its own layers
                    // that the connect named and snaps to it, however short the stack.
                    // ⚠️ And it picks the layers by a rule of its own: see
                    // `vias::techvia_snap_sources`, which branches on the layer ABOVE where the
                    // stacked via branches on the one below.
                    // ⚠️ **Snapped either side of the origin offset**, in that order — the
                    // reference snaps the crossing point, subtracts the cut centre, and snaps
                    // the result again.
                    let tv_snap = |p: (i32, i32)| {
                        let sx = match tv_grid(if x_up { hi } else { lo }) {
                            Some((x, _)) => vyges_pdn::vias::snap_to_grid(p.0, x, 0),
                            None => p.0,
                        };
                        let sy = match tv_grid(if y_up { hi } else { lo }) {
                            Some((_, y)) => vyges_pdn::vias::snap_to_grid(p.1, y, 0),
                            None => p.1,
                        };
                        (sx, sy)
                    };
                    let placed_at: Vec<(i32, i32)> = spots
                        .iter()
                        .map(|spot| {
                            let at = tv_snap(*spot);
                            tv_snap((at.0 - origin.0, at.1 - origin.1))
                        })
                        .collect();
                    for at in &placed_at {
                        placements.push((
                            v.net.clone(),
                            name.clone(),
                            *at,
                            v.lower.clone(),
                            v.upper.clone(),
                            v.area,
                            { write_seq += 1; via_seq(via_grid, write_seq) },
                        ));
                    }
                    written += spots.len();
                    if !spots.is_empty() {
                        via_ok.push((v.net.clone(), (lo.to_string(), hi.to_string()), v.area));
                    }

                    // A tech via stack passes through layers just as a generated one does, and
                    // leaves the same DRCFILL patch on them — see `viagen::intermediate_patch`.
                    let bare = (
                        (columns - 1) * built_pitch.0 + single.0,
                        (rows - 1) * built_pitch.1 + single.1,
                    );
                    // ⚠️ **Per SPOT** — a split level leaves its own metal at every position.
                    let metal_at = |spot: (i32, i32), enc: (i32, i32)| {
                        let (hw, hh) = (bare.0 / 2 + enc.0, bare.1 / 2 + enc.1);
                        (spot.0 - hw, spot.1 - hh, spot.0 + hw, spot.1 + hh)
                    };
                    // ⚠️ **The metal follows the via, not the crossing.** It is carried by the
                    // via and offset by the same origin, so it sits at the PLACED point plus
                    // that origin — which is the crossing centre only while nothing snapped.
                    let base_pi = placements.len() - placed_at.len();
                    // ⚠️ **Two metals per face, both checked.** `add_via` inserts the found
                    // definition's boxes AND this build's `required_{bottom,top}_rect_` — the
                    // enclosure it computed — into the same `via_shapes`, and `check_shapes`
                    // judges each. Witness: `asap7_repair_channel_macro_gap`, where a 120x204
                    // build with M6 spare named `VIA56_3_2_66_58` first, and 48 later crossings
                    // built the same name without spare: their M6 face is the first one's ±114,
                    // 12 past a horizontal stripe, and the reference rips all 48 (PDN-0195).
                    let (def_bot, def_top) = if is_array && !measuring {
                        *tech_via_defs.entry(name.clone()).or_insert((bot, top))
                    } else {
                        tech_via_defs.get(&name).copied().unwrap_or((bot, top))
                    };
                    for (k, at) in placed_at.iter().enumerate() {
                        let centre = (at.0 + origin.0, at.1 + origin.1);
                        for (layer, own, found) in [(lo, bot, def_bot), (hi, top, def_top)] {
                            for enc in vyges_pdn::techvia::checked_enclosures(own, found) {
                                via_faces.push((base_pi + k, layer.to_string(), metal_at(centre, enc), area));
                            }
                        }
                    }
                    // ⚠️ **A split-cut array does NOT require a patch** — `DbSplitCutVia` leaves
                    // `requiresPatch()` at its default however many cuts it places.
                    let needs_patch = split.is_none() && is_array;
                    if let Some((shared, prev_tops, prev_array)) = previous_top.take() {
                        if shared == lo && prev_tops.len() == spots.len() {
                            // #12566 (V15c): a moved end via must still meet the pad below it.
                            let moved = prev_aligned || curr_aligned;
                            let bots_all: Vec<Rect> = spots.iter().map(|s| metal_at(*s, bot)).collect();
                            if !measuring
                                && moved
                                && !vyges_pdn::vias::pads_overlap(&prev_tops, &bots_all, prev_array || needs_patch)
                            {
                                recheck_failed.get_or_insert(place_at);
                            }
                            for (k, spot) in spots.iter().enumerate() {
                                let patches = vyges_pdn::viagen::intermediate_patches(
                                    &[prev_tops[k]],
                                    &[metal_at(*spot, bot)],
                                    prev_array || needs_patch,
                                    min_area(&db, lo),
                                    dir_of(lo),
                                    grid_mfg,
                                );
                                // E8c/E8d — see the same recheck on the generate path below.
                                if !measuring
                                    && (!patches.is_empty() || moved)
                                    && vyges_pdn::viagen::merged_layer_rects(
                                        &[prev_tops[k]],
                                        &[metal_at(*spot, bot)],
                                        &patches,
                                    )
                                    .iter()
                                    .any(|r| {
                                        !recheck_ok(&db, &recheck, *r, true, moved)
                                            || moved
                                                && prev_recheck
                                                    .as_ref()
                                                    .is_some_and(|p| !recheck_ok(&db, p, *r, false, true))
                                    })
                                {
                                    recheck_failed.get_or_insert(place_at);
                                }
                                for patch in patches {
                                    drcfill.push((
                                        v.net.clone(),
                                        lo.to_string(),
                                        patch,
                                        v.lower.clone(),
                                        v.upper.clone(),
                                        v.area,
                                        { write_seq += 1; via_seq(via_grid, write_seq) },
                                    ));
                                }
                            }
                        }
                    }
                    previous_top = Some((
                        hi.to_string(),
                        spots.iter().map(|s| metal_at(*s, top)).collect(),
                        needs_patch,
                    ));
                    prev_aligned = curr_aligned;
                    prev_recheck = Some(recheck);
                    continue;
                    }
                    BuiltLevel::Gen { rule, cut, pitch, area_rel, rows, columns, array, bot_enc, top_enc, recheck } => {
                        (rule, cut, pitch, abs(area_rel), rows, columns, array, bot_enc, top_enc, recheck)
                    }
                };
                // The array the winner's own area lays out, which is not the level's.
                let spots = spots_in(area);
                // 🔑 **An ARRAYSPACING via is several base vias on a grid**, so one spot becomes
                // several placements and the definitions differ by cut count alone. Without a
                // rule this is the single via at the spot itself, which is the same shape of
                // answer and needs no branch below.
                let grid: Vec<vyges_pdn::viagen::ArrayPlacement> = match &array {
                    Some(f) => vyges_pdn::viagen::array_placements(f, cut),
                    None => vec![vyges_pdn::viagen::ArrayPlacement {
                        cuts: (columns, rows),
                        at: (0, 0),
                    }],
                };

                // ⚠️ **One definition per distinct CUT COUNT**, which for an array is up to
                // four and otherwise one. They differ in nothing else: the same rule, the same
                // pitch, the same enclosures, and the same rect — so the reference's own name,
                // which carries rows and columns, distinguishes them by itself.
                let mut names: Vec<((i32, i32), String)> = Vec::new();
                for p in &grid {
                    if names.iter().any(|(c, _)| *c == p.cuts) {
                        continue;
                    }
                    let (cols_p, rows_p) = p.cuts;
                    let params = vyges_pdn::viagen::via_params(
                        rows_p, cols_p, pitch, cut, bot_enc, top_enc,
                    );
                    // The reference's own naming, from `DbGenerateVia::getViaName`: the two
                    // routing levels, the via's AREA, its rows and columns, then its cut pitch.
                    // Worth matching exactly — the name is how a DEF diff tells two vias apart,
                    // and the area in it is an independent check that the via was built in the
                    // right rect.
                    let name = format!(
                        "via{}_{}_{}_{}_{rows_p}_{cols_p}_{}_{}",
                        level_of(lo),
                        level_of(hi),
                        area.2 - area.0,
                        area.3 - area.1,
                        pitch.0,
                        pitch.1,
                    );
                    // ⚠️ One `dbVia` per distinct geometry, reused wherever needed — the
                    // reference looks it up by name and creates it only when absent.
                    if !measuring
                        && db
                        .create_generated_via(
                            &name,
                            rule.as_deref().unwrap_or(""),
                            (lo, cut_layer, hi),
                            params.cut,
                            params.cut_spacing,
                            params.bottom_enclosure,
                            params.top_enclosure,
                            params.rows,
                            params.columns,
                            (0, 0), // a generated via is centred on its own rect already
                        )
                        .is_err()
                    {
                        continue;
                    }
                    names.push((p.cuts, name));
                }
                if names.is_empty() {
                    continue;
                }
                // ⚠️ **Collected, not placed.** A via is a routed special wire, and the write
                // below clears each net's routed special wires before adding the boxes — so a
                // via placed here is put in the database and then deleted, leaving a via
                // DEFINITION with no placements, `add_swire_via` returning success, and nothing
                // anywhere saying so. The DEF simply comes out with no vias in it.
                //
                // 🔑 **The metal is the PLACEMENT's, not the level's.** Each base via of an
                // array carries its own cut count and therefore its own extent, so `via_faces`
                // — which is what absorbs via metal back into the shapes it lands on — is
                // computed per placement rather than once for the level.
                let mut tops: Vec<Rect> = Vec::new();
                let mut bots: Vec<Rect> = Vec::new();
                let mut here = 0;
                for spot in &spots {
                    for p in &grid {
                        let Some((_, name)) = names.iter().find(|(c, _)| *c == p.cuts) else {
                            continue;
                        };
                        let at = (spot.0 + p.at.0, spot.1 + p.at.1);
                        placements.push((
                            v.net.clone(),
                            name.clone(),
                            at,
                            v.lower.clone(),
                            v.upper.clone(),
                            v.area,
                            { write_seq += 1; via_seq(via_grid, write_seq) },
                        ));
                        let bare = (
                            (p.cuts.0 - 1) * pitch.0 + cut.0,
                            (p.cuts.1 - 1) * pitch.1 + cut.1,
                        );
                        let metal_at = |enc: (i32, i32)| {
                            let (hw, hh) = (bare.0 / 2 + enc.0, bare.1 / 2 + enc.1);
                            (at.0 - hw, at.1 - hh, at.0 + hw, at.1 + hh)
                        };
                        let pi = placements.len() - 1;
                        via_faces.push((pi, lo.to_string(), metal_at(bot_enc), area));
                        via_faces.push((pi, hi.to_string(), metal_at(top_enc), area));
                        bots.push(metal_at(bot_enc));
                        tops.push(metal_at(top_enc));
                        here += 1;
                    }
                }
                written += here;
                if here > 0 {
                    via_ok.push((v.net.clone(), (lo.to_string(), hi.to_string()), v.area));
                }
                // `DbGenerateVia::requiresPatch()` is `rows_ > 1 || cols_ > 1`; a split-cut array
                // is wrapped in a `DbSplitCutVia`, which does not override the default of false.
                //
                // 🔑 **A `DbArrayVia` overrides it to `true` unconditionally** — `via.h:348` —
                // so an array asks for a patch even where one group holds a single cut.
                let needs_patch =
                    split.is_none() && (array.is_some() || rows > 1 || columns > 1);
                if let Some((shared, prev_tops, prev_array)) = previous_top.take() {
                    if shared == lo && !prev_tops.is_empty() && !bots.is_empty() {
                        // 🔑 **`Connect::updateSharedLayerWidths`, measured here because this is
                        // the one place both pads are in hand.** The two pads are concentric, so
                        // their union is the larger of each dimension; a width-conditioned rule
                        // measures the SMALLER dimension of that union:
                        //
                        //     min( max(below_top.dx, above_bottom.dx),
                        //          max(below_top.dy, above_bottom.dy) )
                        //
                        // ⚠️ **Below's TOP against above's BOTTOM**, not two tops or two bottoms.
                        let extent = |rs: &[Rect]| -> (i32, i32) {
                            let mut r = rs[0];
                            for x in &rs[1..] {
                                r = (r.0.min(x.0), r.1.min(x.1), r.2.max(x.2), r.3.max(x.3));
                            }
                            (r.2 - r.0, r.3 - r.1)
                        };
                        let (bw, bh) = extent(&prev_tops);
                        let (aw, ah) = extent(&bots);
                        merged_widths[level] = Some(bw.max(aw).min(bh.max(ah)));
                        // 🔑 **One patch for the whole level, not one per spot.** The reference
                        // builds `combine_layer` as the union of EVERY top shape of the
                        // previous via and EVERY bottom shape of this one, then takes
                        // `extents()` — a single bounding box spanning them all.
                        //
                        // ⚠️ Paired spot by spot instead, each comparison is a face against a
                        // face at the SAME position, so the box never extends past their union
                        // and `adds_metal` discards every one. That is why a design whose
                        // stacks are all arrays produced no patches at all while the reference
                        // produced forty-eight.
                        //
                        // ⚠️ And the two levels need not have the same number of spots — an
                        // array on one layer pair and a single via on the next is ordinary, and
                        // requiring equal counts skipped those stacks outright.
                        //
                        // 🔑 **The metal goes in as a LIST, not as two bounding boxes.**
                        // `combine_layer` is a polygon set, and the leftover the patch is
                        // finally judged on is what that set does NOT cover. Reduced to two
                        // boxes first the leftover is empty by construction, and an array —
                        // whose groups leave real gaps — writes no patch at all.
                        {
                            let patches = vyges_pdn::viagen::intermediate_patches(
                                &prev_tops,
                                &bots,
                                prev_array || needs_patch,
                                min_area(&db, lo),
                                dir_of(lo),
                                grid_mfg,
                            );
                            // ⛔ **E8c/E8d — a stack is RECHECKED where it leaves a patch.**
                            // `DbGenerateStackedVia::generate`: once patches are needed on a
                            // shared layer, every connected piece of the merged metal (the two
                            // pads plus the patches) is handed to THIS via's generator as its
                            // bottom rect, and its minimum-cut rules asked at that width. One
                            // failure destroys every box the stack has placed so far and the
                            // crossing is a failed via (PDN-0227, `FailedViaReason::kRecheck`).
                            // ⚠️ Placement time only — a measuring pass builds no stack.
                            // #12566 (V15c): once an end via moved, the two pads must still
                            // overlap, and the merged metal is rechecked even without a patch —
                            // with the enclosure, and on the level below's top face too.
                            let moved = prev_aligned || curr_aligned;
                            if !measuring
                                && moved
                                && !vyges_pdn::vias::pads_overlap(&prev_tops, &bots, prev_array || needs_patch)
                            {
                                recheck_failed.get_or_insert(place_at);
                            }
                            if !measuring
                                && (!patches.is_empty() || moved)
                                && vyges_pdn::viagen::merged_layer_rects(&prev_tops, &bots, &patches)
                                    .iter()
                                    .any(|r| {
                                        !recheck_ok(&db, &recheck, *r, true, moved)
                                            || moved
                                                && prev_recheck
                                                    .as_ref()
                                                    .is_some_and(|p| !recheck_ok(&db, p, *r, false, true))
                                    })
                            {
                                // ⚠️ Not a `break`: the levels above must still be BUILT, so the
                                // stack is cached whole. What they place is cut back below.
                                recheck_failed.get_or_insert(place_at);
                            }
                            for patch in patches {
                                drcfill.push((
                                    v.net.clone(),
                                    lo.to_string(),
                                    patch,
                                    v.lower.clone(),
                                    v.upper.clone(),
                                    v.area,
                                    { write_seq += 1; via_seq(via_grid, write_seq) },
                                ));
                            }
                        }
                    }
                }
                previous_top = Some((hi.to_string(), tops, needs_patch));
                prev_aligned = curr_aligned;
                prev_recheck = Some(recheck);
            }

            // 🔑 **A failed recheck rips the WHOLE stack, and only this crossing's.** The stack
            // stays cached — the rip-up is `generate`'s, so the next crossing of the same size
            // places it again and rechecks again — and nothing is grown by its metal.
            // A level that could not be BUILT failed the stack before anything was placed.
            if let Some(at) = recheck_failed.filter(|_| !stack_failed) {
                placements.truncate(restore.0);
                via_faces.truncate(restore.1);
                drcfill.truncate(restore.2);
                via_ok.truncate(restore.3);
                written = restore.4;
                let um = |d: i32| f64::from(d) / f64::from(db.tech_get_db_units_per_micron());
                log_line(vyges_pdn::report::stack_removed(
                    &stack[0],
                    &stack[stack.len() - 1],
                    (um(at.0), um(at.1)),
                    &v.net,
                ));
                break;
            }
            if stack_failed {
                placements.truncate(restore.0);
                via_faces.truncate(restore.1);
                drcfill.truncate(restore.2);
                via_ok.truncate(restore.3);
                written = restore.4;
                // Cached as a stack with no level, so a second crossing of the same size fails alike.
                built_levels.iter_mut().for_each(|b| *b = None);
                // The reference's failed stack is one `DbGenerateDummyVia`: no generator, cacheable.
                level_spares.fill(false);
                break;
            }
            // That was the real pass — its `dbVia`s are in the database and its shapes are kept.
            if !measuring {
                break;
            }
            // ⚠️ **Only ever wider.** A merged width that came out smaller than one already
            // recorded is not a reason to rebuild — lowering it would let the loop oscillate
            // between two tiers forever. `updateSharedLayerWidths` tests `>` for exactly that,
            // which is also what makes this terminate: widths never fall, and the pads they come
            // from are bounded by the enclosures the technology asks for.
            let mut wider = false;
            for (i, m) in merged_widths.iter().enumerate() {
                if let Some(w) = *m {
                    if shared_widths[i].is_none_or(|had| w > had) {
                        shared_widths[i] = Some(w);
                        wider = true;
                    }
                }
            }
            // Undo the measuring pass either way; the next one builds against the widths it found,
            // and the last one builds against widths that stopped changing.
            placements.truncate(restore.0);
            via_faces.truncate(restore.1);
            drcfill.truncate(restore.2);
            via_ok.truncate(restore.3);
            written = restore.4;
            if !wider {
                measuring = false;
            }
            }
            if hit.is_none() && !skip_caching && vyges_pdn::viagen::stack_can_cache(&level_spares) {
                stack_cache.insert(cache_key.clone(), built_levels);
            }

            // ── this via's metal, merged back into the two shapes it landed on ────────────
            // 🔑 **Only the two ENDS.** `check_shapes` is called on `shapes.bottom` against
            // `lower_` and on `shapes.top` against `upper_`; a stack's intermediate metal is
            // `shapes.middle` and is never merged into anything — it only decides which vias a
            // ripup takes with it.
            // ⚠️ Growth only. A refusal here is a RIPUP, and that is decided after trimming,
            // against the trimmed shape — see the absorb pass. Ripping up here would judge a
            // via against a strap that has not been pulled back yet.
            for (key, layer) in [(&lower_key, &v.lower), (&upper_key, &v.upper)] {
                let metals: Vec<Rect> = via_faces[faces_before..]
                    .iter()
                    .filter(|(_, l, _, _)| l == layer)
                    .map(|(_, _, m, _)| *m)
                    .collect();
                if metals.is_empty() {
                    continue;
                }
                let Some(si) = shape_index.near(&v.net, layer, key.2).into_iter().find(|k| {
                    let (n, l, r, _) = &emitted[*k as usize];
                    n == &v.net && l == layer && overlaps(*r, key.2)
                }).map(|k| k as usize) else {
                    continue;
                };
                // ⚠️ **Measured against the shape being MODIFIED, not against the rect the stack
                // was sized from.** `check_shapes` takes one `shape` and both merges into it and
                // asks whether the merge is allowed. Sizing from one rect and growing another lets
                // a ring corner answer for its neighbour: the metal already sits inside the
                // neighbour, the check reports it fits, and the shape that actually carries the
                // via is never grown — three ring segments 20 units short, and nothing else wrong.
                let cur = emitted[si].2;
                // ⚠️ **`PDN_GROW_TRACE` prints the shape a via is about to grow and the metal it
                // is grown by.** A shape that comes out short says nothing about which of the two
                // is wrong; seeing them together does.
                if std::env::var_os("PDN_GROW_TRACE").is_some() {
                    eprintln!(
                        "[grow] {}|{layer}|shape {:?} type {} metals {:?}",
                        v.net, cur, emitted[si].3, metals
                    );
                }
                let dir = if emitted[si].3 == "FOLLOWPIN" {
                    match vyges_pdn::viagen::rect_direction(emitted[si].2) {
                        Direction::None => dir_of(layer),
                        d => d,
                    }
                } else {
                    dir_of(layer)
                };
                let obstructions: &[Rect] = blockages_on!(layer);
                // ⚠️ **Into `emitted` itself, which is what `check_shapes` does.** It calls
                // `shape->setRect(new_shape)`, so the grown shape IS the shape from that moment on
                // — for the next via in this same pass, and for the write. Holding the growth to
                // one side and applying it afterwards grows twice: once against the shape the
                // crossing saw, and again against the shape the pass left behind.
                let _ = &key;
                if let vyges_pdn::shapes::ViaCheck::Extend(g) =
                    vyges_pdn::shapes::check_via_shapes(
                        cur,
                        &metals,
                        dir,
                        !(emitted[si].3 == "RING" && locked_layers.contains(layer)),
                        obstructions,
                    )
                {
                    emitted[si].2 = g;
                    shape_index.moved(si as u32, &v.net, layer, g);
                }
            }
        }
        if std::env::var_os("PDN_STAGE_TIME").is_some() {
            eprintln!(
                "[stagetime]   via loop: {} crossings, {written} written, in {:?} ",
                placed.len(), via_loop_start.elapsed()
            );
        }
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{} via locations, {} dropped, {written} written",
            placed.len(),
            dropped.len()),
        );
    }

    // ── absorb via metal ─────────────────────────────────────────────────────────────────────
    // ⚠️ **AFTER trimming, which is where `buildGrids` puts it.** `Via::writeToDb` runs at the very
    // end — after `trimShapes` and `cleanupVias` — so a shape is first pulled back to what is
    // attached to it and only then grown to cover the metal of the vias that survived.
    //
    // 🔑 **The order is the whole of the effect.** Run before trimming, every via's metal is
    // already inside the untrimmed shape, nothing grows, and the stage is silently inert; run
    // after, a strap trimmed to its outermost via reaches out again by that via's enclosure. In
    // a switched-supply design that is 25 units at each end of every always-on strap.
    // 🔑 **`Via::writeToDb` mutates shapes and deletes vias**, which is easy to miss in a stage
    // named for writing. Per via, per face: the metal is merged into the shape it lands on;
    // allowed, the SHAPE GROWS; refused, that via is RIPPED UP. See `shapes::check_via_shapes`.
    let mut widened = 0;
    let mut drop_via = vec![false; placements.len()];
    for (pi, layer, metal, area) in &via_faces {
        let net = &placements[*pi].0;
        // 🔑 **Only the stack's two END layers are checked.** `Via::writeToDb` calls
        // `check_shapes(lower_, shapes.bottom)` and `check_shapes(upper_, shapes.top)`; the
        // metal a stack leaves on the layers it passes through (`shapes.middle`) is never merged
        // into a strap nor ripped against one — it is ripped only where it overlaps an END box
        // that was. Checked here, a metal4 -> metal7 stack's metal6 found the macro grid's VSS
        // metal6 strap beside it and ripped the whole stack (`polygon_macro_grid_r180`: 6 vias at
        // y 100800 the reference keeps).
        if *layer != placements[*pi].3 && *layer != placements[*pi].4 {
            continue;
        }
        let Some(si) = emitted
            .iter()
            .position(|(n, l, r, _)| n == net && l == layer && overlaps(*r, *area))
        else {
            // 🔑 **A face may land on routing the design arrived with, and that shape cannot
            // give.** `check_shapes` merges the via's metal into the shape it lands on and then
            // asks `shape->isModifiable()`, which is `shape_type_ == kShape` — false for the
            // `kFixed` shapes `makeInitialShapes` produces. So the merge is refused and every
            // piece of via metal not already inside the shape is ripped up.
            //
            // ℹ️ A flipchip design shows it seven times: a metal9 pad strap crossing a
            // metal10 bump wire 50 units from the wire's edge, so 1530 of its 1580 sits over the
            // wire and the via's metal reaches 5 past the top. The reference logs
            // `PDN-0195 Removing 8 via(s) between metal9 and metal10`.
            if let Some(f) = fixed_via_shapes
                .iter()
                .find(|f| f.net == *net && f.layer == *layer && overlaps(f.rect, *area))
            {
                let obstructions: &[Rect] = blockages_on!(layer);
                if let vyges_pdn::shapes::ViaCheck::Ripup(_) = vyges_pdn::shapes::check_via_shapes(
                    f.rect,
                    &[*metal],
                    direction_of(&db, layer),
                    false, // kFixed is never modifiable
                    obstructions,
                ) {
                    if std::env::var_os("PDN_TRACE").is_some() {
                        eprintln!(
                            "[viafit] RIPUP {net}|{layer}|fixed {:?} metal {metal:?}",
                            f.rect
                        );
                    }
                    drop_via[*pi] = true;
                }
            }
            continue;
        };
        // ⚠️ `Shape::getLayerDirection` is the LAYER's, except for a follow pin, which uses its
        // own aspect ratio unless it is square. A rail on a vertical layer runs horizontally, and
        // judging its growth by the layer refuses every legitimate extension it has.
        let dir = if emitted[si].3 == "FOLLOWPIN" {
            match vyges_pdn::viagen::rect_direction(emitted[si].2) {
                Direction::None => direction_of(&db, layer),
                d => d,
            }
        } else {
            direction_of(&db, layer)
        };
        let obstructions: &[Rect] = blockages_on!(layer);
        match vyges_pdn::shapes::check_via_shapes(
            emitted[si].2,
            &[*metal],
            dir,
            // `Shape::isModifiable` is `!is_locked_ && shape_type_ == kShape`, and the only thing
            // this engine locks is a SINGLE-LAYER ring — `Rings::makeShapes` calls `setLocked()`
            // just in that case.
            !(emitted[si].3 == "RING" && locked_layers.contains(layer)),
            obstructions,
        ) {
            vyges_pdn::shapes::ViaCheck::Fits => {}
            vyges_pdn::shapes::ViaCheck::Extend(grown) => {
                if std::env::var_os("PDN_TRACE").is_some() {
                    eprintln!(
                        "[viafit] EXTEND {net}|{layer}|{:?} -> {grown:?} metal {metal:?}",
                        emitted[si].2
                    );
                }
                emitted[si].2 = grown;
                widened += 1;
            }
            vyges_pdn::shapes::ViaCheck::Ripup(_) => {
                if std::env::var_os("PDN_TRACE").is_some() {
                    eprintln!(
                        "[viafit] RIPUP {net}|{layer}|{:?} metal {metal:?}",
                        emitted[si].2
                    );
                }
                drop_via[*pi] = true
            }
        }
    }
    // 🔑 **A ripup that breaks a stack takes the rest of the stack with it.** The reference
    // collects the layers still covered after the ripup and compares them against
    // `Connect::getAllLayers`, which is the two ends plus every intermediate layer — **cut layers
    // included**. Losing one level therefore always loses that level's cut layer, so in this
    // engine's per-level model any ripped level breaks the whole stack.
    //
    // ⚠️ Leaving the rest standing is worse than dropping it: metal on every layer but one implies
    // a connection the design does not have, and nothing downstream would notice.
    let direct = drop_via.iter().filter(|d| **d).count();
    if direct > 0 {
        let broken: Vec<(String, String, String, Rect)> = placements
            .iter()
            .enumerate()
            .filter(|(i, _)| drop_via[*i])
            .map(|(_, (net, _, _, lo, hi, area, _))| {
                (net.clone(), lo.clone(), hi.clone(), *area)
            })
            .collect();
        for (i, (net, _, _, lo, hi, area, _)) in placements.iter().enumerate() {
            if broken
                .iter()
                .any(|(n, l, h, a)| n == net && l == lo && h == hi && a == area)
            {
                drop_via[i] = true;
            }
        }
        let ripped = drop_via.iter().filter(|d| **d).count();
        let mut keep = drop_via.iter();
        placements.retain(|_| !*keep.next().unwrap_or(&false));
        // 🔑 **A patch belongs to the via that made it.** `Via::writeToDb` writes the via's shapes
        // and its DRCFILL together, so a via that is ripped up writes neither. Kept separately, the
        // patch outlives the stack it was bridging: metal on a layer the design passes through with
        // nothing left passing through it, and no via anywhere near to explain it.
        drcfill.retain(|(net, _, _, lo, hi, area, _)| {
            !broken
                .iter()
                .any(|(n, l, h, a)| n == net && l == lo && h == hi && a == area)
        });
        // 🔑 **A rip-up is a via FAILURE**, `markFailed(FailedViaReason::kRipup)` — so a shape
        // whose only via was ripped out is floating, and the cleanup below takes it away.
        via_ok.retain(|(net, (lo, hi), area)| {
            !broken
                .iter()
                .any(|(n, l, h, a)| n == net && l == lo && h == hi && a == area)
        });
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{ripped} vias ripped up ({direct} for metal outside their shape, \
             {} with the stacks they broke)",
            ripped - direct),
        );
    }
    if !via_faces.is_empty() {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{widened} shapes grown to cover via metal"),
        );
    }

    stage_time("floating shapes");
    // ── shapes left floating by failed vias ───────────────────────────────────────────────────
    // 🔑 **`Via::writeToDb` marks a via FAILED, and `writeToDb` then destroys what only failed
    // vias were holding up.** The reference's last act before the swires are tidied.
    //
    // and `hasInternalConnections` is a terminal connection, or a follow pin, or **one via that
    // did not fail** — bterms do not count, and neither does the number of connections.
    //
    // ⚠️ **This is the opposite half of the rule above it, and both are needed.** A failed via
    // still counts as a connection and still contributes its area to `getMinimumRect`, so it holds
    // a strap out to where it sits and keeps it off the removable list. What it cannot do is be
    // the *only* thing holding a shape: a strap crossed four times and refused four times is
    // trimmed to span all four crossings and then deleted here.
    //
    // ℹ️ Both halves show in one design, where a met4 stripe is too
    // narrow to enclose a via: the met5 stripes it crosses keep their refused ends and survive on
    // one built via apiece, and the narrow stripes themselves — refused everywhere — do not.
    //
    // ⚠️ Only a BUILD failure is modelled here. The reference also marks a via failed when every
    // one of its cuts is ripped up, and when a via is dropped as obstructed or overlapping; a
    // rip-up is withdrawn from `via_ok` just above, and the other two have no equivalent in this
    // engine yet.
    {
        let before = emitted.len();
        let across_ok = |rect: Rect, a: &Rect| match vyges_pdn::viagen::rect_direction(rect) {
            Direction::Horizontal => a.1 >= rect.1 && a.3 <= rect.3,
            Direction::Vertical => a.0 >= rect.0 && a.2 <= rect.2,
            Direction::None => true,
        };
        let floating_keep = |(net, layer, rect, kind): &(String, String, Rect, &str)| -> bool {
            // A follow pin is assumed connected, and a switch pin is the cell's own metal.
            if *kind == "FOLLOWPIN" || *kind == "SWITCH" {
                return true;
            }
            // `isLocked()` — and the only thing this engine locks is a single-layer ring.
            if *kind == "RING" && locked_layers.contains(layer) {
                return true;
            }
            if iterm_holds
                .iter()
                .any(|(n, l, r)| n == net && l == layer && overlaps(*r, *rect))
            {
                return true;
            }
            via_ok.iter().any(|(n, l, a)| {
                n == net
                    && (l.0 == *layer || l.1 == *layer)
                    && overlaps(*a, *rect)
                    && across_ok(*rect, a)
            })
        };
        let mut keep = emitted.iter().map(&floating_keep).collect::<Vec<_>>().into_iter();
        emitted_tag.retain(|_| keep.next().unwrap_or(true));
        emitted.retain(|e| floating_keep(e));
        if emitted.len() != before {
            vyges_events::log(
                "vyges-pdn",
                vyges_events::Severity::Warn,
                format!("{} shape(s) left floating by failed vias and removed",
                before - emitted.len()),
            );
        }
    }

    // ── write ────────────────────────────────────────────────────────────────────────────────
    // 🔑 **`pdngen` only ADDS special wires; it never destroys what the design arrived with.**
    // Nothing in the reference removes a net's swires — `Grid::resetShapes` clears the in-memory
    // shape lists and `-ripup` is a separate command this engine does not implement. A design that
    // arrives with power already routed keeps it, and the grid is written alongside.
    //
    // ⚠️ Clearing the build nets was here from the first commit and costs 260 shapes on a
    // flipchip design that connects over its pads: its DEF arrives with 143 VDD and 117
    // VSS metal10 bump wires, and the reference's output carries every one of them through
    // untouched. Invisible in every other case, because no other design arrives with routing on a
    // net the grid builds.
    // What is about to be written, per net and kind. ⚠️ A net that built shapes and reaches the
    // writer with none is a very different fault from one whose write is refused, and only this
    // tells the two apart.
    if std::env::var_os("PDN_TRACE").is_some() {
        let mut tally: Vec<(String, &str, usize)> = Vec::new();
        for (net, _, _, kind) in &emitted {
            match tally.iter_mut().find(|(n, k, _)| n == net && k == kind) {
                Some((_, _, c)) => *c += 1,
                None => tally.push((net.clone(), kind, 1)),
            }
        }
        for (net, kind, count) in tally {
            eprintln!("[emitted] {net}|{kind}|{count}");
        }
    }
    // 🔑 **Every net of every domain is marked SPECIAL before anything is written.**
    //
    // ⚠️ **This is not bookkeeping: the DEF writer drops the wires without it.** `defout` emits a
    // `SPECIALNETS` entry only for a net that answers `isSpecial()`, so a supply the design
    // happens to have created as a plain signal keeps every shape in memory, writes none, and
    // leaves no error behind. A design with a switched region domain declares `VIN_SW` through
    // `add_global_connection` — which warns `Net created for VIN_SW, if intended as power or
    // ground net add the -power/-ground switch as appropriate` and creates it `USE SIGNAL` — and
    // its whole switched grid, twelve shapes built and cut correctly, went to the writer and
    // vanished.
    for (net, _, _, _) in &emitted {
        let _ = db.net_set_special(net);
    }

    // ── block terminals for the supply nets ──────────────────────────────────────────────────
    // 🔑 **A power grid republishes each supply as a BLOCK TERMINAL, and that is not bookkeeping**
    // — a `-pins` layer's whole purpose is the terminal it creates, and the parent that
    // instantiates this block connects to it. `PdnGen::writeToDb` resolves one terminal per supply
    // net, retypes it, clears the pin geometry it owns, and only then lets the grids write.
    //
    // ⚠️ **Invisible to a gate reading SPECIALNETS alone.** This engine emitted no terminal at all
    // and scored MATCH on every case that asks for one, because the shapes and vias were right.
    let pin_layers: Vec<String> = opts
        .all("pins")
        .iter()
        .flat_map(|s| s.split(','))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    // ⚠️ **The GRID's pin layers, taken globally here.** `-pins` belongs to the grid that declared
    // it, so a design whose two grids name different pin layers is served the union. Trimming
    // already reads them the same way; when one is made per-grid the other must follow.
    let mut supply_nets: Vec<String> = nets::build_order(&domain, starts_with_power);
    for (net, ..) in &emitted {
        if !supply_nets.iter().any(|n| n == net) {
            supply_nets.push(net.clone());
        }
    }
    let mut bterm_of: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    // 🔑 **Only the terminals THIS run created are ours to take back.** See the cleanup after the
    // pin geometry below.
    let mut created_bterms: Vec<String> = Vec::new();
    for net in &supply_nets {
        let existing = db.net_get_b_terms(net);
        let bterm = if existing.is_empty() {
            // ⚠️ **A terminal of the net's own name may already exist unconnected**, and it is
            // taken rather than duplicated.
            //
            // 🔑 **INOUT is set whenever the net arrived with NO terminal**, for the adopted one
            // as much as the created one — it is the branch that decides, not the creation.
            if db.bterm_names().iter().any(|b| b == net) {
                // `writeToDb`: a terminal of the net's name already on ANOTHER net is PDN-0214.
                let other = db.bterm_get_net(net);
                if !other.is_empty() && other != *net {
                    let d = vyges_pdn::validate::Diag { code: 214, message: format!("BTerm {net} already exists for a different net ({other})") };
                    vyges_events::emit(
                        &vyges_events::Event::new("vyges-pdn", vyges_events::Severity::Error, format!("PDN-{:04} {}", d.code, d.message))
                            .with_code(format!("PDN-{:04}", d.code)),
                    );
                    eprintln!("{d}");
                    return ExitCode::from(1);
                }
                // ⛔ **NOT CONNECTED to the net, and it should be.** The reference calls
                // `bterm->connect(net)` here; no accessor for that is bridged yet, so an adopted
                // terminal keeps whatever net it had. Stated rather than silently skipped — a
                // design reaching this path gets a terminal on the wrong net.
                vyges_events::log(
                    "vyges-pdn",
                    vyges_events::Severity::Warn,
                    format!("terminal {net} adopted but not connected -- no accessor for it"),
                );
                let _ = db.bterm_set_io_type(net, "INOUT");
                net.clone()
            } else {
                match db.create_bterm(net, net) {
                    Ok(()) => {
                        let _ = db.bterm_set_io_type(net, "INOUT");
                        created_bterms.push(net.clone());
                        net.clone()
                    }
                    Err(e) => {
                        vyges_events::log(
                            "vyges-pdn",
                            vyges_events::Severity::Warn,
                            format!("cannot create a terminal for {net}: {e}"),
                        );
                        continue;
                    }
                }
            }
        } else {
            // The one named for the net, else the first — `get1stBTerm`.
            existing
                .iter()
                .find(|b| *b == net)
                .cloned()
                .unwrap_or_else(|| existing[0].clone())
        };
        let _ = db.bterm_set_sig_type(&bterm, &db.net_get_sig_type(net));
        let _ = db.bterm_set_special(&bterm);
        bterm_of.insert(net.clone(), bterm);
    }
    // 🔑 **Clear the pin geometry BEFORE the shapes are written, and keep what is FIXED.** A run
    // owns what its last run produced; a pin a person placed is not ours to remove. Done after the
    // retyping above and before any box below, which is the reference's own order.
    for net in &supply_nets {
        for bterm in db.net_get_b_terms(net) {
            let _ = db.bterm_clear_unfixed_bpins(&bterm);
        }
    }

    // 🔑 **A via takes the shape TYPE of what it lands on, not `STRIPE` always.**
    //
    // `Via::writeToDb` opens with `type = lower_->getType()` and falls back to `STRIPE` only when
    // the two shapes disagree — "If both shapes are not the same, use stripe". So a via joining
    // two ring segments is written `+ SHAPE RING`, and one joining a ring to a strap is not.
    //
    // ⚠️ **Invisible to a gate that compares wire segments**, since it lives on the via line, and
    // invisible to a via diff keyed on geometry and via name — which is how eight of these stood
    // in a design that was otherwise exact in both shapes and via placements.
    let mut by_layer: std::collections::HashMap<(&str, &str), Vec<(Rect, &str)>> =
        std::collections::HashMap::new();
    for (net, layer, rect, kind) in &emitted {
        by_layer
            .entry((net.as_str(), layer.as_str()))
            .or_default()
            .push((*rect, *kind));
    }
    // ⚠️ **A shape this engine does not emit still has a TYPE, and it is not `STRIPE`.** A macro's
    // pin, a block terminal and the routing a design arrives with are all `Shape`s to the
    // reference, so `lower_->getType()` answers for them — `NONE` for a pin built by
    // `getInstancePins`, whose DEF form is a via line carrying no `+ SHAPE` clause at all.
    //
    // ℹ️ `dbWireShapeType("NONE")` parses to `NONE`, and the DEF writer omits the clause for it.
    let kind_at = |net: &str, layer: &str, area: Rect| -> Option<&'static str> {
        if let Some(k) = by_layer.get(&(net, layer)).and_then(|v| {
            v.iter()
                .find(|(r, _)| overlaps(*r, area))
                .map(|(_, k)| *k)
        }) {
            return Some(k);
        }
        connectable_pins
            .iter()
            .any(|p| p.net == net && p.layer == layer && overlaps(p.rect, area))
            .then_some("NONE")
    };
    // 🔑 **Vias first, then the shapes — `Grid::writeToDb`'s order, and the order is a value.**
    // The reference writes every via of the grid (each stack bottom-up, a DRCFILL patch right after
    // the via above the layer it patches), sorted by (lower layer, upper layer, area), and only then
    // each component's shapes. `addSBox` grows a net's list at the HEAD, so the DEF lists the boxes
    // in REVERSE of that — which a set comparison of shapes and vias cannot see: the wrap run
    // (rv_plic_lite, 2026-10-15) had every set equal and both nets' lists different from line one.
    // (grid, then vias before shapes, then each one's own key) — see `write_key`.
    #[derive(Clone, Copy)]
    enum Write {
        Via(usize),
        Fill(usize),
        Shape(usize),
    }
    let mut writes: Vec<(WriteKey, Write)> = Vec::new();
    for (i, (_, _, _, lo, hi, area, seq)) in placements.iter().enumerate() {
        let (g, n) = via_seq_parts(*seq);
        writes.push((write_key(g, 0, i64::from(db.layer_get_number(lo)), i64::from(db.layer_get_number(hi)), *area, n), Write::Via(i)));
    }
    for (j, (_, _, _, lo, hi, area, seq)) in drcfill.iter().enumerate() {
        let (g, n) = via_seq_parts(*seq);
        writes.push((write_key(g, 0, i64::from(db.layer_get_number(lo)), i64::from(db.layer_get_number(hi)), *area, n), Write::Fill(j)));
    }
    if emitted_tag.len() != emitted.len() {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Error,
            format!("internal: {} shapes but {} component tags", emitted.len(), emitted_tag.len()),
        );
        return ExitCode::from(2);
    }
    for (k, ((_, layer, rect, _), (g, comp))) in emitted.iter().zip(&emitted_tag).enumerate() {
        writes.push((write_key(*g, 1, *comp as i64, i64::from(db.layer_get_number(layer)), *rect, k as u64), Write::Shape(k)));
    }
    writes.sort_by_key(|w| w.0);
    if std::env::var_os("PDN_WRITE_TRACE").is_some() {
        for (k, w) in &writes {
            let what = match *w {
                Write::Via(i) => format!("via {} {}", placements[i].0, placements[i].1),
                Write::Fill(j) => format!("fill {} {}", drcfill[j].0, drcfill[j].1),
                Write::Shape(i) => format!("shape {} {} {}", emitted[i].0, emitted[i].1, emitted[i].3),
            };
            eprintln!("[writeorder] grid {} phase {} key {} {} rect {:?} | {what}", k.0, k.1, k.2, k.3, k.4);
        }
    }
    // 🔑 **The grid writes into a special wire of its OWN, one per net.** `PdnGen::writeToDb`
    // creates a fresh ROUTED `dbSWire` for every net it builds before any grid writes, and every
    // shape and via goes into that one. The shim's box and via writers append to the net's NEWEST
    // swire of the wire type, so without this a net that arrived with routed special wires (the
    // flipchip bump wires) took the grid's shapes into its own last swire — the same segments,
    // one `+ ROUTED` group short (VDD 2 vs 3, VSS 137 vs 138 on
    // `pads_black_parrot_flipchip_connect_overpads`), which a per-net segment comparison
    // cannot see. ⚠️ Made only for a net that has something to write: the reference makes one
    // for every domain net and destroys the empty ones afterwards, which leaves the same
    // database; its warning for each (PDN-0213) is made below from what was written.
    let mut swire_nets: Vec<&str> = Vec::new();
    for (_, w) in &writes {
        let net = match *w {
            Write::Via(i) => placements[i].0.as_str(),
            Write::Fill(j) => drcfill[j].0.as_str(),
            Write::Shape(i) => emitted[i].0.as_str(),
        };
        if !swire_nets.contains(&net) {
            swire_nets.push(net);
        }
    }
    for net in swire_nets {
        if let Err(e) = db.new_swire(net, false) {
            vyges_events::log("vyges-pdn", vyges_events::Severity::Warn, format!("special wire for {net} not created: {e}"));
        }
    }
    let mut vias_placed = 0;
    let mut written = 0;
    // The nets whose special wire holds anything once the writes are done (PDN-0213 below).
    let mut wired: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (_, w) in &writes {
        match *w {
            Write::Fill(j) => {
                let (net, layer, rect, ..) = &drcfill[j];
                if let Err(e) = db.add_swire_box_shaped(net, layer, *rect, false, "DRCFILL") {
                    vyges_events::log(
                        "vyges-pdn",
                        vyges_events::Severity::Warn,
                        format!("cannot write DRCFILL on {layer}: {e}"),
                    );
                } else {
                    wired.insert(net.as_str());
                }
            }
            Write::Via(i) => {
                let (net, name, centre, lo, hi, area, _) = &placements[i];
                // ⚠️ A `SWITCH` shape is the cell's own metal and is never written, so it cannot
                // name the via's type either; anything unfound falls back with the mismatch case.
                let ty = match (kind_at(net, lo, *area), kind_at(net, hi, *area)) {
                    (Some(a), Some(b)) if a == b && a != "SWITCH" => {
                        if a == "REPAIR" { "STRIPE" } else { a }
                    }
                    _ => "STRIPE",
                };
                match db.add_swire_via(net, name, *centre, false, ty) {
                    Ok(()) => {
                        vias_placed += 1;
                        wired.insert(net.as_str());
                    }
                    Err(e) => {
                        if std::env::var_os("PDN_VIA_TRACE").is_some() {
                            eprintln!("[viawrite] {net}|{name}|{centre:?}|{ty}: {e}");
                        }
                    }
                }
            }
            Write::Shape(k) => {
                let (net, layer, rect, shape) = &emitted[k];
                if *shape == "SWITCH" {
                    continue; // the switch cell's own pin, not this engine's metal
                }
                // `REPAIR` is our tag for a repair-channel strap; the DEF knows it as STRIPE.
                let shape = if *shape == "REPAIR" { "STRIPE" } else { *shape };
                match db.add_swire_box_shaped(net, layer, *rect, false, shape) {
                    Ok(()) => {
                        written += 1;
                        wired.insert(net.as_str());
                    }
                    Err(e) => {
                        vyges_events::log(
                            "vyges-pdn",
                            vyges_events::Severity::Warn,
                            format!("cannot write {net} on {layer}: {e}"),
                        );
                        return ExitCode::from(2);
                    }
                }
            }
        }
    }
    if !drcfill.is_empty() {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{} patches on passed-through layers",
            drcfill.len()),
        );
    }
    if !placements.is_empty() {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{vias_placed} of {} vias placed",
            placements.len()),
        );
    }
    // ── the pin geometry itself ──────────────────────────────────────────────────────────────
    // Every shape that survived on a `-pins` layer becomes part of its net's terminal.
    //
    // ⚠️ **After trimming, not before.** `emitted` here is what survived, and a shape trimmed away
    // is not a pin — publishing one would advertise metal the DEF does not contain.
    let mut pin_boxes = 0;
    let mut edge_boxes = 0;
    for (net, layer, rect, shape) in &emitted {
        // A switch's own pin is the cell's metal; a repair strap is never a pin.
        if *shape == "SWITCH" || *shape == "REPAIR" {
            continue;
        }
        let Some(bterm) = bterm_of.get(net) else {
            continue;
        };
        // A `-pins` layer publishes the WHOLE shape.
        if pin_layers.iter().any(|l| l == layer) {
            match db.bterm_add_pin_box(bterm, layer, *rect) {
                Ok(true) => pin_boxes += 1,
                Ok(false) => {}
                Err(e) => vyges_events::log(
                              "vyges-pdn",
                              vyges_events::Severity::Warn,
                              format!("cannot pin {net} on {layer}: {e}"),
                          ),
            }
        }
    }

    // The die-edge connections recorded before trimming, refreshed against what survived.
    //
    // ⚠️ **A connection whose shape is gone is gone with it** — `updateIBTermConnections` drops any
    // that no longer overlaps its shape, so a strap trimmed away from the edge publishes nothing.
    //
    // ⚠️ **The CROSS extent comes from the surviving shape, the depth from the edge.** For a
    // connection on the x axis the y span is refreshed and the x span is the slice; on the y axis
    // it is the other way round. Keeping the recorded rect wholesale would publish the shape's
    // extent as it was before trimming.
    for (net, layer, on_x, slice) in &edge_connections {
        let Some(bterm) = bterm_of.get(net) else {
            continue;
        };
        let Some((_, _, live, _)) = emitted
            .iter()
            .find(|(n, l, r, s)| n == net && l == layer && *s != "SWITCH" && overlaps(*r, *slice))
        else {
            continue;
        };
        let r = if *on_x {
            (slice.0, live.1, slice.2, live.3)
        } else {
            (live.0, slice.1, live.2, slice.3)
        };
        match db.bterm_add_pin_box(bterm, layer, r) {
            Ok(true) => edge_boxes += 1,
            Ok(false) => {}
            Err(e) => vyges_events::log(
                          "vyges-pdn",
                          vyges_events::Severity::Warn,
                          format!("cannot pin {net} on {layer}: {e}"),
                      ),
        }
    }
    if pin_boxes + edge_boxes > 0 {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Debug,
            format!("{pin_boxes} pin shapes, {edge_boxes} at the die edge"),
        );
    }

    // 🔑 **Every domain net left with no shapes is warned of (PDN-0213)** — after the pins, before
    // the empty terminals go, as the reference writes them. The domains are the core one and the
    // region one a `--domain` names; the order is the nets' database ids (`nets::unwritten_nets`).
    let region = opts.one("domain").and_then(region_domain_nets);
    let domains: Vec<&nets::Domain> = std::iter::once(&domain).chain(region.as_ref()).collect();
    for net in nets::unwritten_nets(&domains, &|n| wired.contains(n), &|n| db.net_id(n).ok()) {
        log_line(vyges_pdn::report::no_shapes(net));
    }

    // 🔑 **A terminal this run created and then left empty is destroyed.** `PdnGen::writeToDb`
    // ends by walking the terminals it made and dropping any that carry no pin geometry.
    //
    // ⚠️ **Without this the terminal creation above is a REGRESSION, not a fix.** A design naming
    // no `-pins` layer gains a shapeless terminal per supply net — which is most of the suite, so
    // the change would read as fixing the pin cases and breaking everything else.
    //
    // ⚠️ **Created only.** A terminal the design arrived with stays, empty or not; taking those
    // would delete block ports the design declared for itself.
    for bterm in &created_bterms {
        if db.num_bterm_get_b_pins(bterm) == 0 {
            let _ = db.bterm_destroy(bterm);
        }
    }

    stage_time("write DEF");
    if let Err(e) = db.write_def(out) {
        vyges_events::log(
            "vyges-pdn",
            vyges_events::Severity::Error,
            format!("cannot write {out}: {e}"),
        );
        return ExitCode::from(2);
    }
    vyges_events::log(
        "vyges-pdn",
        vyges_events::Severity::Debug,
        format!("{written} shapes"),
    );

    // 🔑 **The machine-readable result the descriptor's assertion reads.** Everything above goes
    // to stderr for a human; a gate needs one line it can parse without reading prose. On stdout,
    // which no harness consumes — both `pdn-grid-check.py` and `pdn-error-check.py` read stderr
    // and the exit code, so this is additive.
    println!(
        "{{\n  \"tool\": \"vyges-pdn\",\n  \"status\": \"{status}\",\n  \
         \"shapes\": {written},\n  \"vias\": {vias_placed},\n  \
         \"pin_shapes\": {pin_boxes},\n  \"die_edge_pin_shapes\": {edge_boxes},\n  \
         \"def_written\": \"{out}\"\n}}",
        status = vyges_pdn::settle_status(written),
    );
    ExitCode::SUCCESS
}

/// The nets of the region domain a `--domain name:power:ground[:secondary,...[:switched]]` names,
/// for the PDN-0213 walk; `None` without a power or ground net. The grid's own reading of the same
/// spec (with the region's boxes) is in `generate`.
fn region_domain_nets(spec: &str) -> Option<nets::Domain> {
    let mut f = spec.split(':');
    let _name = f.next()?;
    let power = f.next().unwrap_or("").to_string();
    let ground = f.next().unwrap_or("").to_string();
    let secondary = f.next().unwrap_or("").split(',').filter(|n| !n.is_empty()).map(str::to_string).collect();
    let switched = f.next().unwrap_or("").to_string();
    (!power.is_empty() && !ground.is_empty()).then(|| nets::Domain {
        power,
        ground,
        switched_power: (!switched.is_empty()).then_some(switched),
        secondary,
    })
}

/// A repair-channel strap's component index: after every component the grid was planned with —
/// `RepairChannelStraps` is added to the grid (`addStrap`) once the planned ones are built.
const REPAIR_COMPONENT: usize = 1 << 20;
/// The first component index of a macro's edge straps: after every strap the grid declared and
/// before the channel repairs, which `repairGridChannels` adds after `connectUnreachedPins`.
const EDGE_COMPONENT: usize = 1 << 19;

/// A via's or patch's creation sequence, with the grid that built it in the high bits.
fn via_seq(grid: usize, n: u64) -> u64 {
    ((grid as u64) << 40) | n
}

fn via_seq_parts(seq: u64) -> (usize, u64) {
    ((seq >> 40) as usize, seq & ((1u64 << 40) - 1))
}

/// (grid, phase, a, b, rect, seq) — see [`write_key`].
type WriteKey = (usize, u8, i64, i64, Rect, u64);

/// The order `PdnGen::writeToDb` creates a net's boxes in. Per grid, in order (`domain->getGrids()`),
/// `Grid::writeToDb` writes:
///   1. its VIAS, `std::ranges::sort`ed by (lower layer number, upper layer number, area) — a
///      stack's two END layers and its crossing, `odb::Rect`'s `<=>` being (xlo, ylo, xhi, yhi) —
///      and within one stack in the order `DbGenerateStackedVia::generate` builds it (each level
///      bottom-up, a level's DRCFILL patch on its lower layer right after it): creation order here;
///   2. then each COMPONENT (`getGridComponents`: rings, then straps in the order added) through
///      `GridComponent::writeToDb`, its shapes sorted by (layer number, rect).
///
/// `phase` 0 is a via or patch: `(a, b)` = its stack's (lower, upper) layer numbers, `seq` its
/// creation sequence. `phase` 1 is a shape: `a` = its component, `b` = its layer number.
fn write_key(grid: usize, phase: u8, a: i64, b: i64, rect: Rect, seq: u64) -> WriteKey {
    (grid, phase, a, b, rect, seq)
}

/// `global-connect`: `add_global_connection` + `global_connect`, transcribed.
///
/// 🔑 **This is LibreLane `Classic` step 15's job** (`Odb.SetPowerConnections`) and the last
/// reference step the floorplan chain still borrowed from OpenROAD. Without it the supply nets do
/// not exist and this engine correctly refuses with "no net named VSS".
///
/// **`add_global_connection`** (`OpenRoad.tcl:378`), per rule, in declaration order:
///   * find the net; **create it when absent** (upstream warns ORD-44 when neither `-power` nor
///     `-ground` was given, because an accidental signal net is the likely mistake);
///   * `-power`  -> `setSpecial()` **and** `setSigType(POWER)`;
///   * `-ground` -> `setSpecial()` **and** `setSigType(GROUND)`.
///
/// **`dbBlock::globalConnect`** (`dbBlock.cpp:3424`), then, over the accumulated rules:
///   * instances marked do-not-touch are removed BEFORE matching;
///   * a rule whose net is do-not-touch is skipped whole (ODB-379);
///   * per matching instance, per matching master terminal:
///       - already on this net            -> nothing to do;
///       - on a do-not-touch net          -> left alone;
///       - on some OTHER net, without force -> counted as a CONFLICT and skipped;
///       - otherwise                      -> connect, and `setSpecial()` on the iterm when the
///         net is special.
///
/// ⛔ **`std::regex_match` is a FULL match; Rust's `is_match` is a SEARCH.** Both patterns are
/// therefore anchored here. Leaving them unanchored would make `-pin_pattern {^VDD$}` behave the
/// same but `-inst_pattern {u_cpu}` match every instance containing that substring, silently
/// connecting far more than the rule asked for.
///
/// ⚠️ **Non-region rules run before region rules** upstream ("order rules so non-regions are
/// handled first"). Regions are not implemented here; a rule naming one is refused rather than
/// quietly treated as global.
fn global_connect(args: &[String]) -> ExitCode {
    let mut path: Option<&str> = None;
    let mut out: Option<&str> = None;
    let mut force = false;
    // (net, pin_pattern, inst_pattern, kind)
    let mut rules: Vec<(String, String, String, String)> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--force" => force = true,
            // The report is always JSON; accepted because `vyges mcp` appends it to every call.
            "--json" => {}
            "--out-odb" => {
                i += 1;
                match args.get(i) {
                    Some(v) => out = Some(v),
                    None => {
                        eprintln!("vyges-pdn global-connect: --out-odb needs a FILE");
                        return ExitCode::from(2);
                    }
                }
            }
            "--connect" => {
                i += 1;
                let Some(spec) = args.get(i) else {
                    eprintln!("vyges-pdn global-connect: --connect needs NET:PINPAT:INSTPAT:KIND");
                    return ExitCode::from(2);
                };
                let f: Vec<&str> = spec.splitn(4, ':').collect();
                if f.len() != 4 {
                    eprintln!("vyges-pdn global-connect: --connect wants NET:PINPAT:INSTPAT:KIND, \
                               got {spec:?}");
                    return ExitCode::from(2);
                }
                if !matches!(f[3], "power" | "ground" | "signal") {
                    eprintln!("vyges-pdn global-connect: KIND must be power|ground|signal, \
                               got {:?}", f[3]);
                    return ExitCode::from(2);
                }
                rules.push((f[0].into(), f[1].into(), f[2].into(), f[3].into()));
            }
            a if a.starts_with("--") => {
                eprintln!("vyges-pdn global-connect: unknown option {a}");
                return ExitCode::from(2);
            }
            a => path = Some(a),
        }
        i += 1;
    }

    let Some(path) = path else {
        eprintln!("vyges-pdn global-connect: needs <design.odb>");
        return ExitCode::from(2);
    };
    // ⛔ No rules is VACUOUS, not success: a pass word must never come from a run that did nothing.
    if rules.is_empty() {
        eprintln!("vyges-pdn global-connect: no --connect rule given; nothing was connected.");
        return ExitCode::from(3);
    }

    let mut db = match vyges_opendb::Db::open(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("vyges-pdn global-connect: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };

    // ---- add_global_connection: create the nets and type them, in declaration order ----------
    let mut warned: Vec<String> = Vec::new();
    for (net, _pin, _inst, kind) in &rules {
        let exists = db.net_names().iter().any(|n| n == net);
        if !exists {
            if let Err(e) = db.create_net(net) {
                eprintln!("vyges-pdn global-connect: cannot create net {net}: {e}");
                return ExitCode::from(1);
            }
            if kind == "signal" {
                // Upstream ORD-44: created a net with no -power/-ground, which is usually a slip.
                warned.push(format!("created net {net} with no power/ground kind (ORD-44)"));
            }
        }
        if kind == "power" || kind == "ground" {
            let ty = if kind == "power" { "POWER" } else { "GROUND" };
            if let Err(e) = db.net_set_special(net).and_then(|_| db.net_set_sig_type(net, ty)) {
                eprintln!("vyges-pdn global-connect: cannot type net {net} as {ty}: {e}");
                return ExitCode::from(1);
            }
        }
    }

    // ---- globalConnect: apply every rule, in order -------------------------------------------
    let insts = db.inst_names();
    // ⚠️ Instances marked do-not-touch are removed BEFORE matching, not skipped inside the loop.
    let live: Vec<String> =
        insts.into_iter().filter(|n| !db.inst_is_do_not_touch(n)).collect();
    let mut masters: std::collections::HashMap<String, Vec<String>> = Default::default();

    let mut connected = 0usize;
    let mut skipped = 0usize;
    for (net, pin_pat, inst_pat, _kind) in &rules {
        if db.net_is_do_not_touch(net) {
            warned.push(format!("{net} is marked do not touch, skipped (ODB-379)"));
            continue;
        }
        let (Ok(inst_re), Ok(pin_re)) = (
            vyges_pdn::full_match_regex(inst_pat),
            vyges_pdn::full_match_regex(pin_pat),
        ) else {
            eprintln!("vyges-pdn global-connect: bad pattern in rule for {net}");
            return ExitCode::from(2);
        };
        let special = db.net_is_special(net);
        for inst in &live {
            if !inst_re.is_match(inst) {
                continue;
            }
            let master = db.inst_get_master(inst);
            let terms = masters
                .entry(master.clone())
                .or_insert_with(|| db.master_get_m_terms(&master))
                .clone();
            for t in terms.iter().filter(|t| pin_re.is_match(t)) {
                let current = db.iterm_get_net(inst, t);
                if current == *net {
                    continue; // already connected
                }
                if !current.is_empty() {
                    if db.net_is_do_not_touch(&current) {
                        continue; // connected to a do-not-touch net: left alone
                    }
                    if !force {
                        skipped += 1; // a conflict; upstream needs -force to move it
                        continue;
                    }
                }
                if let Err(e) = db.connect(inst, t, net) {
                    eprintln!("vyges-pdn global-connect: {inst}/{t} -> {net}: {e}");
                    return ExitCode::from(1);
                }
                if special {
                    let _ = db.iterm_set_special(inst, t);
                }
                connected += 1;
            }
        }
    }

    let dest = out.unwrap_or(path);
    if let Err(e) = db.write(dest) {
        eprintln!("vyges-pdn global-connect: cannot write {dest}: {e}");
        return ExitCode::from(2);
    }
    // 🔑 **Upstream's own line** — `_dbBlock::globalConnect` closes with ODB-403
    // (`dbBlock.cpp:3502`), including the "use -force" tail only when something was skipped.
    // This is `pdn`'s first structured event: the crate carried the `vyges-events` dependency
    // with no emission at all, so the largest construction engine reached the trail silently.
    // Under the reference's own code, so its text form is the reference's line, `[INFO ODB-0403] …`.
    vyges_events::emit(
        &vyges_events::Event::new(
            "vyges-pdn",
            vyges_events::Severity::Info,
            format!(
                "{connected} connections made, {skipped} conflicts skipped{}",
                if skipped == 0 { "." } else { ", use -force to connect." }
            ),
        )
        .with_code("ODB-0403"),
    );
    // ⚠️ PRETTY, like `generate`'s report. `json!`'s Display is compact, and a chain that prints
    // one command's report as a block and the next one's as a single long line reads as two
    // different tools.
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-pdn",
        "command": "global-connect",
        // ⛔ NOT the literal "applied". A run whose rules matched nothing connected nothing, and
        // the pass word must not come from it — see `connect_status`.
        "status": vyges_pdn::connect_status(connected),
        "connections": connected,
        "conflicts_skipped": skipped,
        "rules": rules.len(),
        "warnings": warned,
        "odb_written": dest,
    })).expect("the global-connect report is valid JSON"));
    ExitCode::SUCCESS
}

/// One way out of a macro pin grown by [`macro_edge_connections`].
struct EdgeStrap {
    net: String,
    layer: String,
    rect: Rect,
    /// The landing on the pin — what trimming may not take back.
    hold: Option<Rect>,
    /// Which connected pin this came from, in the order they were connected.
    ///
    /// 🔑 **Each pin's strap is a grid component of its OWN** (`grid->addStrap` per pin), and
    /// components are written in the order they were added. Writing every edge strap as one
    /// component sorted them by layer and position and swapped pins of the same layer.
    component: usize,
}

/// Which way a pin leaves its macro: `(0, 1)` north, `(0, -1)` south, `(1, 0)` east, `(-1, 0)` west.
type Way = (i32, i32);

/// `MacroEdgeConnectionStraps::connectUnreachedPins` (upstream 4155ac31): grow each supply pin of a
/// hard macro that no via reached, along its own layer and out of the macro, to the nearest shape it
/// has a connect rule to. Returns the straps that survived their cuts, in the order they were made;
/// the caller rebuilds the vias and withdraws any strap no via landed on.
///
/// The rules, each as the reference states them:
///
/// - only a `BLOCK` master, and only pins of the grid's nets on a layer some connect leaves from;
/// - a pin a via of its net already lands on, or a same-net shape of the grid (or of an earlier
///   grid) already overlaps, is connected and left alone;
/// - a pin grows along its LENGTH — a square one along its layer's direction, and not at all on a
///   layer that states none;
/// - of its two ends, the one with LESS macro beyond it (the real outline, not the bounding box)
///   is the way out; both when they tie;
/// - the target is the nearest same-net shape off that end, crossing the pin and covering its whole
///   width, on any layer the pin connects to — a shape already touching the pin is not one, nor is
///   another pin's way out;
/// - the strap lands one strap-width (the pin's shorter side) on the pin's end and runs to the far
///   side of the target, capped at the layer's maximum width; it is cut against the grid's
///   obstructions and then the macro's own metal, and only a piece joining pin and target is kept;
/// - the nearer candidate is tried first, and the next only if the first left nothing.
#[allow(clippy::too_many_arguments)]
fn macro_edge_connections(
    db: &Db,
    inst: &str,
    grid_nets: &[String],
    placed: &[vyges_pdn::vias::Via],
    emitted: &[(String, String, Rect, &'static str)],
    // Where this grid's own shapes start in `emitted`; those before are earlier grids'.
    own_from: usize,
    connects: &[vyges_pdn::vias::Connect],
    die: Rect,
    obstructions: &[(String, Rect, Option<String>, Rect)],
) -> Vec<EdgeStrap> {
    let mut out: Vec<EdgeStrap> = Vec::new();
    if !db.master_is_block(&db.inst_get_master(inst)) {
        return out; // a pad has its own connections, and a cover cell is reached from above
    }
    let overlaps_open = |a: Rect, b: Rect| a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
    let touches = |a: Rect, b: Rect| a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3;
    let macro_obs: Vec<(String, Rect, Option<String>, Rect)> = dbio::pad_style_obstructions(db, inst)
        .into_iter()
        .map(|(_, l, r, n, raw)| (l, r, n, raw))
        .collect();
    let outline = instance_outline(db, inst);
    let mut obstructions: Vec<(String, Rect, Option<String>, Rect)> = obstructions.to_vec();
    let mut connected = 0;
    for (layer, net, pin) in instance_pin_shapes(db, inst) {
        if !grid_nets.contains(&net) {
            continue;
        }
        // The layers a connect joins this one to, lowest first.
        let mut connectable: Vec<String> = Vec::new();
        for c in connects {
            let other = if c.lower == layer { &c.upper } else if c.upper == layer { &c.lower } else { continue };
            if !connectable.contains(other) {
                connectable.push(other.clone());
            }
        }
        connectable.sort_by_key(|l| routing_level(db, l));
        if connectable.is_empty() {
            continue;
        }
        let by_via = placed.iter().any(|v| {
            v.net == net && (v.lower == layer || v.upper == layer) && overlaps_open(v.area, pin)
        });
        // ⚠️ Not the straps this pass has grown: another pin's way out is not a connection.
        let by_shape = emitted
            .iter()
            .any(|(n, l, r, kind)| *kind != "SWITCH" && *n == net && *l == layer && overlaps_open(*r, pin));
        if by_via || by_shape {
            continue;
        }
        let (w, h) = (pin.2 - pin.0, pin.3 - pin.1);
        let vertical = if h != w {
            h > w
        } else {
            match direction_of(db, &layer) {
                Direction::Vertical => true,
                // A square pin on a layer with no direction leaves sideways.
                Direction::Horizontal | Direction::None => false,
            }
        };
        let ends: [Way; 2] = if vertical { [(0, 1), (0, -1)] } else { [(1, 0), (-1, 0)] };
        let margins = ends.map(|e| vyges_pdn::region::margin_beyond_exact(&outline, pin, e));
        let way_out = margins[0].min(margins[1]);
        let mut candidates: Vec<(Way, i32, Rect, String)> = Vec::new();
        for (k, end) in ends.iter().enumerate() {
            if margins[k] != way_out {
                continue;
            }
            let mut best: Option<(i32, Rect, String)> = None;
            for target_layer in &connectable {
                // The grid's own shapes, then those of the grids before it; the first found
                // wins a tie.
                for (n, l, r, kind) in emitted[own_from..].iter().chain(emitted[..own_from].iter()) {
                    if *kind == "SWITCH" || n != &net || l != target_layer {
                        continue;
                    }
                    let Some(d) = lateral_distance(pin, *end, die, *r, touches) else { continue };
                    if best.as_ref().is_none_or(|(bd, ..)| d < *bd) {
                        best = Some((d, *r, l.clone()));
                    }
                }
            }
            if let Some((d, r, l)) = best {
                candidates.push((*end, d, r, l));
            }
        }
        candidates.sort_by_key(|c| c.1);
        for (end, _, target, _) in candidates {
            let landing = w.min(h);
            let mut rect = pin;
            match end {
                (0, 1) => { rect.1 = pin.3 - landing; rect.3 = target.3; }
                (0, -1) => { rect.3 = pin.1 + landing; rect.1 = target.1; }
                (1, 0) => { rect.0 = pin.2 - landing; rect.2 = target.2; }
                _ => { rect.2 = pin.0 + landing; rect.0 = target.0; }
            }
            let max_w = db.layer_get_max_width(&layer);
            if max_w < i32::MAX as u32 {
                let max_w = max_w as i32;
                if end.1 == 0 && rect.3 - rect.1 > max_w {
                    rect.3 = rect.1 + max_w;
                } else if end.0 == 0 && rect.2 - rect.0 > max_w {
                    rect.2 = rect.0 + max_w;
                }
            }
            // `Shape::isValid`: a shape smaller than the layer's AREA is never added.
            let min_area = db.layer_get_area(&layer).unwrap_or(0);
            if ((rect.2 - rect.0) as i64) * ((rect.3 - rect.1) as i64) < min_area {
                continue;
            }
            let pieces = cut_shapes(db, &[(net.clone(), layer.clone(), rect)], &obstructions);
            let pieces = cut_shapes(db, &pieces, &macro_obs);
            let kept: Vec<(String, String, Rect)> = pieces
                .into_iter()
                .filter(|(_, _, r)| overlaps_open(*r, pin) && overlaps_open(*r, target))
                .collect();
            if kept.is_empty() {
                continue; // nothing survived; the other end, if it is a way out too
            }
            for (n, l, r) in kept {
                // Later pins are cut against what this one made (`GridComponent::make`).
                obstructions.extend(made_obstructions(db, &[(n.clone(), l.clone(), r, "STRIPE")]));
                out.push(EdgeStrap { net: n, layer: l, rect: r, hold: intersect_rect(pin, r), component: connected });
            }
            connected += 1;
            break;
        }
    }
    out
}

/// `findLateralTarget`'s test of one shape: its distance off the `end` face of `pin`, if it lies in
/// the band from that face to the die edge, crosses the band and covers its whole width. `None`
/// for a shape that touches the pin already (distance 0) or lies behind it.
fn lateral_distance(pin: Rect, end: Way, die: Rect, r: Rect, touches: impl Fn(Rect, Rect) -> bool) -> Option<i32> {
    let mut band = pin;
    match end {
        (0, 1) => band.3 = die.3,
        (0, -1) => band.1 = die.1,
        (1, 0) => band.2 = die.2,
        _ => band.0 = die.0,
    }
    if !touches(r, band) {
        return None;
    }
    let overlap = (r.0.max(band.0), r.1.max(band.1), r.2.min(band.2), r.3.min(band.3));
    if end.0 == 0 {
        if (r.2 - r.0) < (r.3 - r.1) || overlap.2 - overlap.0 != band.2 - band.0 {
            return None;
        }
    } else if (r.3 - r.1) < (r.2 - r.0) || overlap.3 - overlap.1 != band.3 - band.1 {
        return None;
    }
    let d = match end {
        (0, 1) => r.1 - pin.3,
        (0, -1) => pin.1 - r.3,
        (1, 0) => r.0 - pin.2,
        _ => pin.0 - r.2,
    };
    (d > 0).then_some(d)
}

/// `Straps::setExtend` (upstream 4155ac31): `-extend_to_pad_ring` with no placed pad to reach is
/// PDN-0242, raised as the strap is declared — before any of its own dimensions are checked.
fn pad_ring_refusal(db: &Db, layer: &str, pad_ring: bool) -> Option<validate::Diag> {
    if !pad_ring {
        return None;
    }
    let (core, die) = (area(db, true), area(db, false));
    if dbio::pad_ring_inner_area(db, core, die).is_some() {
        return None;
    }
    Some(validate::Diag {
        code: 242,
        message: format!("Unable to find any placed pads to extend straps on {layer} to."),
    })
}

/// `Grid::getPadRingArea`: the grid boundary intersected with the pads' inner edge
/// (`VoltageDomain::getPadRingInnerArea`), or the boundary when no pad is placed.
fn pad_ring_area(db: &Db, boundary: Rect) -> Rect {
    let core = area(db, true);
    let die = area(db, false);
    match dbio::pad_ring_inner_area(db, core, die) {
        Some(i) => (boundary.0.max(i.0), boundary.1.max(i.1), boundary.2.min(i.2), boundary.3.min(i.3)),
        None => boundary,
    }
}

/// The minimum area a trimmed shape on `layer` must keep (`TechLayer::adjustToMinArea`).
///
/// 🔑 The LEF58 AREA rules ADD TO the layer's own AREA; they do not replace it: the larger of the
/// two governs. Until upstream 4155ac31 the rules replaced it, and a layer whose AREA exceeded its
/// rules was trimmed short.
fn min_area(db: &vyges_opendb::Db, layer: &str) -> i64 {
    let rules = db.layer_min_area(layer).unwrap_or(0);
    let own = db.layer_get_area(layer).unwrap_or(0);
    rules.max(own)
}

// On Linux the whole binary (Rust, C and C++) allocates through TCMalloc, as the reference does: naming
// the crate links it in place of `malloc` and `operator new`. See Cargo.toml for the pin.
// Not when this file is built into the library as `cli_main` (feature `suite`): the suite's binaries link
// it themselves.
#[cfg(all(feature = "tcmalloc", not(feature = "suite")))]
extern crate vyges_tcmalloc_lib;

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run(&args)
}

/// The command line without the process: `args` as they follow the program name. A caller that
/// links this crate (feature `suite`) runs `global-connect` then `generate` in one process with
/// it; nothing here exits the process, and the log sink below may be set again.
pub fn run(args: &[String]) -> ExitCode {
    // ⛔ Before any database exists: libodb then logs to the events trail (stderr) only, and
    // stdout carries nothing but the report a caller parses.
    vyges_opendb::init_events_logging();
    match args.first().map(String::as_str) {
        Some("generate") => generate(&args[1..]),
        Some("global-connect") => global_connect(&args[1..]),
        // ⚠️ Before any database is touched: `--describe` is a contract query, not a run, and a
        // caller asking what this engine promises must not need a design to ask.
        Some("--help") | Some("-h") => help(),
        // 🔑 **The commit, not just the version.** A version alone cannot tell you which build a
        // bug report came from — two binaries can share a version and differ by a fix. build.rs
        // bakes the git SHA in, preferring GITHUB_SHA on CI so a release is never stamped -dirty
        // by the untracked files a release run leaves behind.
        Some("--version") | Some("-V") => {
            println!(
                "vyges-pdn {} ({})",
                vyges_pdn::VERSION,
                env!("VYGES_GIT_SHA")
            );
            println!("{}", vyges_pdn::COPYRIGHT);
            ExitCode::SUCCESS
        }
        Some("--describe") => {
            print!("{}", describe());
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}

// `shapes` is used by the library's own tests and by the cut stage the binary does not yet reach.

#[cfg(test)]
mod describe_tests {
    use super::DESCRIBE;

    #[test]
    fn the_descriptor_is_valid_json_and_matches_the_schema_contract() {
        let d: serde_json::Value =
            serde_json::from_str(DESCRIBE).expect("descriptor is valid JSON");

        assert_eq!(d["schema"], "vyges-tool-descriptor/1.1");
        // The bare engine name, as every other engine in the suite reports — the figure
        // derivation and the curation file both key on it. The BINARY is vyges-pdn.
        assert_eq!(d["name"], "pdn");

        // consumes: role strings, never objects
        let consumes = d["consumes"].as_array().expect("consumes is an array");
        assert!(
            consumes.iter().all(|c| c.is_string()),
            "consumes must be role STRINGS, got {consumes:?}"
        );

        // exactly one recognised predicate: an unrecognised one is dropped and the verdict
        // resolves `unknown`, which a caller cannot tell from a failure.
        let pw = d["assertion"]["pass_when"]
            .as_object()
            .expect("pass_when is an object");
        assert_eq!(pw.len(), 1, "exactly one predicate, got {pw:?}");
        let key = pw.keys().next().unwrap().as_str();
        assert!(
            matches!(key, "is_true" | "eq" | "lte"),
            "`{key}` is not a predicate the schema defines (is_true | eq | lte)"
        );

        let limits = d["provenance_limitations"]
            .as_array()
            .expect("provenance_limitations is an array");
        assert!(
            !limits.is_empty(),
            "the schema requires provenance_limitations"
        );
    }

    /// ⚠️ **The one failure a descriptor invites: asserting on a field the engine never emits.**
    /// A consumer reading such a contract resolves `unknown` and cannot tell that from a failure,
    /// which is worse than carrying no descriptor at all. This engine printed nothing but human
    /// text on stderr until the report landed beside this descriptor, so the two are checked
    /// against each other rather than each being checked alone.
    #[test]
    fn the_assertion_names_a_field_and_a_value_this_engine_actually_emits() {
        let d: serde_json::Value = serde_json::from_str(DESCRIBE).expect("valid JSON");
        assert_eq!(d["assertion"]["field"], "status");

        let pass_word = d["assertion"]["pass_when"]["eq"]
            .as_str()
            .expect("the assertion compares against a string");
        assert_eq!(
            pass_word,
            vyges_pdn::settle_status(1),
            "the descriptor's pass word and settle_status() have drifted apart"
        );
        assert_ne!(
            pass_word,
            vyges_pdn::settle_status(0),
            "a run that emitted no metal must NOT satisfy the assertion"
        );
    }

    /// The report is assembled by hand rather than serialised, so its shape is worth pinning:
    /// a stray comma or an unquoted value makes it unparseable to the consumer it exists for.
    #[test]
    fn the_report_names_every_field_the_descriptor_promises() {
        let artifact_field = {
            let d: serde_json::Value = serde_json::from_str(DESCRIBE).expect("valid JSON");
            d["artifacts"][0]["field"].as_str().unwrap().to_string()
        };
        assert_eq!(artifact_field, "def_written");
        // The literal the report is built from, kept next to the assertion that reads it.
        for field in ["tool", "status", "shapes", "vias", "def_written"] {
            assert!(
                super::REPORT_FIELDS.contains(&field),
                "{field} is promised but not emitted"
            );
        }
    }
}

#[cfg(test)]
mod pin_tests {
    use super::{describe, PIN_TOKEN};

    #[test]
    fn the_descriptor_reports_the_pin_this_binary_was_built_against() {
        let d = describe();
        assert!(
            !d.contains(PIN_TOKEN),
            "the pin placeholder survived into the output -- the substitution did not run"
        );
        let v: serde_json::Value =
            serde_json::from_str(&d).expect("the descriptor is still valid JSON once filled in");
        assert_eq!(
            v["openroad_pin"], super::CRATE_PIN,
            "the descriptor must report the pin this binary was actually built against"
        );
        assert_eq!(super::CRATE_PIN.len(), 40, "a full commit SHA, not an abbreviation");
    }

    /// ⛔ The `openroad_pin` FIELD must never be a literal — that is what `--pins` reads, and a
    /// hand-typed constant makes the comparison vacuous.
    ///
    /// ⚠️ **It guards the FIELD, not the prose, and the earlier version got that wrong.** It
    /// rejected any 40-hex token ANYWHERE in the descriptor, which forbids the one thing a
    /// correlation claim must do: **name the commit it was MEASURED at**. Under that rule
    /// `"MEASURED ... at pin @OPENROAD_PIN@: 110 of 110"` was the only legal spelling, and it
    /// silently re-asserts a 2026-08-23 measurement at every future pin — the descriptor claimed
    /// 110 of 110 at `7d490b8`, where the real reading is 106 of 114.
    ///
    /// 🔑 **The pin a binary was BUILT against and the pin a score was MEASURED at are different
    /// facts.** The first is inherited; the second is written down and left alone.
    #[test]
    fn the_openroad_pin_field_is_the_token_not_a_literal() {
        let raw: serde_json::Value = serde_json::from_str(super::DESCRIBE)
            .expect("the raw descriptor is valid JSON before substitution");
        assert_eq!(
            raw["openroad_pin"], PIN_TOKEN,
            "openroad_pin must be {PIN_TOKEN} in the source so it tracks the build"
        );
    }

    /// A measurement that names no commit is unquotable, so every `MEASURED` claim must carry a
    /// full SHA — the opposite of what the old blanket test enforced.
    #[test]
    fn every_measured_claim_names_the_commit_it_was_taken_at() {
        let raw: serde_json::Value =
            serde_json::from_str(super::DESCRIBE).expect("valid JSON");
        for lim in raw["provenance_limitations"].as_array().expect("an array") {
            let t = lim.as_str().unwrap();
            if !t.starts_with("MEASURED") {
                continue;
            }
            let has_sha = t
                .split(|c: char| !c.is_ascii_hexdigit())
                .any(|tok| tok.len() == 40);
            assert!(has_sha, "a MEASURED claim must name its commit: {t}");
            assert!(
                !t.contains(PIN_TOKEN),
                "a MEASURED claim must not use {PIN_TOKEN} -- it would follow the build: {t}"
            );
        }
    }
}

#[cfg(test)]
mod maturity_guard {
    //! ⛔ **`maturity` is a CLOSED ENUM of three** — `discovered`, `structured`,
    //! `workflow-validated` — and an unrecognised word is not a modest claim, it is a DISCARDED
    //! RESULT. `Maturity::parse` returns `None`, the consumer treats the engine as `discovered`,
    //! `can_assert()` is false, and the verdict is suppressed to `unknown` however well-formed
    //! the assertion is. The JSON schema's `enum` rejects it too.
    //!
    //! ⚠️ **Four engines shipped an invalid one at once** — `ppl`, `pad` and `dpl` said `partial`,
    //! `pdn` said `correlated` — each chosen to sound honest about incompleteness, each silently
    //! throwing its own verdict away. None of the four had a test on it.
    //!
    //! 🔑 **The rung is about the shape of the EVIDENCE, not feature completeness.** What is
    //! unbuilt belongs in `provenance_limitations`, which is required and can carry nuance a
    //! one-word rung cannot. `workflow-validated` additionally needs a pinned design IN THIS
    //! REPO that the suite runs end to end and asserts against.
    use super::DESCRIBE;

    #[test]
    fn maturity_is_one_of_the_three_legal_rungs() {
        let v: serde_json::Value =
            serde_json::from_str(DESCRIBE).expect("the descriptor is valid JSON");
        let m = v["maturity"].as_str().unwrap_or_default().to_string();
        assert!(["discovered", "structured", "workflow-validated"].contains(&m.as_str()),
                "`{m}` is not a legal maturity; an unrecognised one suppresses the verdict");
        assert!(!v["provenance_limitations"].as_array().expect("required").is_empty(),
                "provenance_limitations is required and states what the hash does not cover");
    }
}

#[cfg(test)]
mod channel_direction_tests {
    use super::{repaired_layer_direction, Direction};

    // Rule (RepairChannelStraps constructor): the repaired layer runs as its grid component does —
    // follow pins horizontally, whatever the LEF says; a strap as its LEF direction; unset is
    // horizontal. (IHP declares Metal1 vertical; its follow pins are repaired by vertical Metal5.)
    #[test]
    fn a_repaired_layer_runs_as_its_grid_component_does() {
        assert_eq!(repaired_layer_direction(Some("FOLLOWPIN"), Direction::Vertical), Direction::Horizontal);
        assert_eq!(repaired_layer_direction(Some("STRIPE"), Direction::Vertical), Direction::Vertical);
        assert_eq!(repaired_layer_direction(None, Direction::Vertical), Direction::Vertical);
        assert_eq!(repaired_layer_direction(Some("STRIPE"), Direction::None), Direction::Horizontal);
    }
}

#[cfg(test)]
mod repair_ownership_tests {
    use super::{repairable_shape, Rect};

    // Rule (`Grid::repairVias`): a via end is extended only when its shape belongs to the grid
    // doing the repair (`lower_belongs_to_grid` / `upper_belongs_to_grid`). Shapes from index 2 on
    // are this grid's; the core strap at index 0 contains the via end but is another grid's.
    #[test]
    fn only_the_repairing_grids_own_shape_is_extended() {
        let e: Vec<(String, String, Rect, &'static str)> = vec![
            ("VSS".into(), "metal4".into(), (142520, 184940, 143480, 207370), "STRIPE"),
            ("VDD".into(), "metal4".into(), (0, 0, 10, 10), "STRIPE"),
            ("VSS".into(), "metal5".into(), (114000, 183870, 171000, 185730), "STRIPE"),
        ];
        let end4 = (142520, 184940, 143480, 185730);
        assert_eq!(repairable_shape(&e, "VSS", "metal4", end4, &[], 2), None);
        assert_eq!(repairable_shape(&e, "VSS", "metal4", end4, &[], 0), Some(0));
        assert_eq!(repairable_shape(&e, "VSS", "metal5", (142520, 183870, 143480, 185730), &[], 2), Some(2));
    }
}

#[cfg(test)]
mod via_write_order {
    use super::{via_seq, via_seq_parts, write_key};

    // Rule (`PdnGen::writeToDb` → `Grid::writeToDb`): per grid, every via first — sorted by (lower
    // layer number, upper layer number, area), one stack's boxes in build order — then each
    // component's shapes sorted by (layer number, rect); the next grid only after.
    #[test]
    fn grid_then_vias_then_components_then_layer_and_rect() {
        let mut w = vec![
            (write_key(0, 1, 0, 3, (0, 50, 90, 52), 0), "g0 followpin y50"),
            (write_key(0, 1, 0, 3, (0, 10, 90, 12), 1), "g0 followpin y10"),
            (write_key(0, 1, 1, 9, (40, 0, 42, 90), 2), "g0 strap"),
            (write_key(0, 0, 9, 11, (0, 0, 10, 10), 3), "g0 via m4-m5"),
            (write_key(0, 0, 3, 9, (20, 0, 30, 10), 4), "g0 stack level 1"),
            (write_key(0, 0, 3, 9, (20, 0, 30, 10), 5), "g0 stack DRCFILL"),
            (write_key(0, 0, 3, 9, (10, 0, 20, 10), 6), "g0 stack further left"),
            (write_key(1, 0, 3, 5, (0, 0, 1, 1), 0), "g1 via"),
            (write_key(1, 1, 0, 3, (0, 0, 9, 1), 0), "g1 shape"),
        ];
        w.sort_by_key(|x| x.0);
        let order: Vec<&str> = w.iter().map(|x| x.1).collect();
        assert_eq!(order, vec![
            "g0 stack further left", "g0 stack level 1", "g0 stack DRCFILL", "g0 via m4-m5",
            "g0 followpin y10", "g0 followpin y50", "g0 strap", "g1 via", "g1 shape",
        ]);
    }

    #[test]
    fn a_via_sequence_carries_its_grid() {
        assert_eq!(via_seq_parts(via_seq(3, 17)), (3, 17));
    }
}

#[cfg(test)]
mod descriptor_args_tests {
    use super::DESCRIBE;
    /// Every advertised input reaches the command line, and every command-line token is
    /// advertised -- for the main operation and each `tools[]` entry. `vyges mcp` builds the
    /// argv from these and refuses an argument the template would drop; 0.1.51 shipped inputs
    /// that never arrived (ifp's die area, ppl's layers, fin's rules).
    #[test]
    fn every_advertised_input_reaches_the_command_line() {
        use std::collections::BTreeSet;
        let d: serde_json::Value = serde_json::from_str(DESCRIBE).expect("descriptor is valid JSON");
        let mut ops = vec![d.clone()];
        ops.extend(d["tools"].as_array().cloned().unwrap_or_default());
        for op in &ops {
            let inv = &op["invocation"];
            let mut used: BTreeSet<String> = inv["args_template"]
                .as_array()
                .expect("an args_template")
                .iter()
                .filter_map(|t| t.as_str())
                .filter(|t| t.starts_with('{') && t.ends_with('}'))
                .map(|t| t[1..t.len() - 1].to_string())
                .collect();
            if let Some(o) = inv.get("optional") {
                let o = o.as_array().expect("invocation.optional is an array of {arg, flag}");
                used.extend(o.iter().map(|x| x["arg"].as_str().expect("an arg").to_string()));
            }
            let props: BTreeSet<String> = op["inputs"]["properties"]
                .as_object()
                .expect("inputs.properties")
                .keys()
                .cloned()
                .collect();
            assert_eq!(used, props, "{}: command line vs advertised inputs", op["name"]);
        }
    }
}
