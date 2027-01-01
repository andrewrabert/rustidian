"""Evaluate reference-algorithm corrections in a disposable copy of the pinned crate.

Run on the remote worker. The application dependency graph is unchanged.
Hachure/curve corrections port MIT-licensed Rough.js 4.6.4 and hachure-fill 0.5.2.
Copyright (c) 2019, 2023 Preet Shihn. See REFERENCE_LICENSE.
"""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

manifest = Path(__file__).with_name("Cargo.toml").resolve()
metadata = json.loads(subprocess.check_output([
    "cargo", "+1.95.0", "metadata", "--format-version", "1", "--manifest-path", str(manifest)
]))
package = next(p for p in metadata["packages"] if p["name"] == "roughr-merman")
assert package["version"] == "0.13.1"
source = Path(package["manifest_path"]).parent
copy = Path(tempfile.mkdtemp(prefix="rustidian-renderer-reference-")) / "roughr"
shutil.copytree(source, copy)

def edit(relative, before, after):
    path = copy / relative
    text = path.read_text()
    assert before in text, (relative, before)
    path.write_text(text.replace(before, after))

scan = "src/filler/scan_line_hachure.rs"
edit(scan, "options: &Options,", "options: &mut Options,")
edit(scan, "    gap = f32::max(gap, 0.1);", """    gap = f32::max(gap, 0.1);
    let step = if options.roughness.unwrap_or(0.0) >= 1.0 && options.random() > 0.7 {
        gap
    } else { 1.0 };""")
edit(scan, "(&mut polygons, _c(gap), control)", "(&mut polygons, _c(gap), _c(step), control)")
edit(scan, "    gap: F,\n    control:", "    gap: F,\n    step: F,\n    control:")
edit(scan, "(polygon_list, gap, &mut UnlimitedWork)", "(polygon_list, gap, gap, &mut UnlimitedWork)")
edit(scan, "    let mut y = edges.first().unwrap().ymin;", "    let mut y = edges.first().unwrap().ymin;\n    let mut iteration = F::zero();")
# Rough.js starts an edge at its own endpoint, even when the scanline is already past it.
edit(scan, """            let mut edge = edges[next_edge].clone();""", """            let edge = edges[next_edge].clone();""")
edit(scan, """            if edge.ymin < y {
                edge.x = edge.x + (y - edge.ymin) * edge.islope;
                finite(&[edge.x])?;
            }
""", "")
edit(scan, "        if active_edges.len() > 1 {", "        if active_edges.len() > 1 && (step != F::one() || iteration % gap == F::zero()) {")
edit(scan, """            if !active_edges.len().is_multiple_of(2) {
                return Err(WorkError::InvalidGeometry);
            }
""", "")
edit(scan, "euclid::Point2D::new(ce.edge.x, y)", "euclid::Point2D::new((ce.edge.x + _c(0.5)).floor(), y)")
edit(scan, "euclid::Point2D::new(ne.edge.x, y)", "euclid::Point2D::new((ne.edge.x + _c(0.5)).floor(), y)")
edit(scan, "        y = advance(y, gap)?;", "        y = advance(y, step)?;\n        iteration = iteration + F::one();")
edit(scan, "(gap * ae.edge.islope)", "(step * ae.edge.islope)")
# Solid curve fills follow the actual cubic curve, not a flattened polygon.
path = copy / "src/generator.rs"
text = path.read_text()
start = text.index("        if options.fill.is_some() && points.len() >= 3 {", text.index("    pub fn curve<F>"))
end = text.index("\n        if options.stroke.is_some()", start)
text = text[:start] + """        if options.fill.is_some() && points.len() >= 3 {
            if options.fill_style == Some(FillStyle::Solid) {
                let mut fill_options = options.clone();
                fill_options.disable_multi_stroke = Some(true);
                fill_options.roughness = options.roughness.map(|value| if value == 0.0 { 0.0 } else { value + 0.8 });
                let mut fill = curve(points, &mut fill_options);
                fill.op_set_type = OpSetType::FillPath;
                fill.ops = fill.ops.into_iter().enumerate()
                    .filter(|(index, op)| *index == 0 || op.op != OpType::Move)
                    .map(|(_, op)| op).collect();
                paths.push(fill);
            } else if let Some(crv) = curve_to_bezier(points, _c(0.0)) {
                let poly_points = points_on_bezier_curves(&crv, _c(10.0),
                    Some((_c::<F>(1.0) + _c::<F>(options.roughness.unwrap_or(0.0))) / _c(2.0)));
                paths.push(pattern_fill_polygons(&mut vec![poly_points], &mut options));
            }
        }
""" + text[end:]
# Path generation consumes the outline random stream before generating fills.
before = """        } else if options.fill.is_some() {
            if options.fill_style == Some(FillStyle::Solid) {
                paths.push(solid_fill_polygon(&sets, &mut options));
            } else {
                paths.push(pattern_fill_polygons(&mut sets, &mut options));
            }
            None
"""
assert text.count(before) == 1, "path outline order"
text = text.replace(before, before.replace(
    "            if options.fill_style", "            let outline = svg_normalized_segments(segments, &mut options);\n            if options.fill_style"
).replace("            None\n", "            Some(outline)\n"))
path.write_text(text)
with manifest.open("a") as output:
    output.write('\n[patch.crates-io]\nroughr-merman = { path = ' + json.dumps(str(copy)) + ' }\n')
print("Prepared reference corrections in disposable Rust dependency")
