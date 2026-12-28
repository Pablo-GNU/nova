#!/usr/bin/env python3
"""Validate the digital geometry of the ESP32 case; printed tolerances are untested.

C1 checks print meshes and bed fit; C2 checks assembly clearances and orientation;
C3 checks access, fasteners and moving parts; C4 checks desk contact and balance;
C5 checks print overhangs and bridges.

Usage: check.py [--asm DIR]. Without --asm, assembly STLs are exported using
OPENSCAD (default: openscad). Assembly coordinates are seen from the front:
x points right, y points up, and z points from the glass towards the back.
"""
import argparse
import itertools
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile

import manifold3d as m
import numpy as np
import shapely
from shapely.geometry import MultiPoint, Point, Polygon
from shapely.ops import unary_union
import trimesh

ROOT = Path(__file__).resolve().parent
PARTS = ("fit-test", "front", "speaker-chin", "back", "leg", "boot-button")
BED = np.array([220.0, 220.0, 250.0])


def box(extents, center):
    return m.Manifold.cube(extents, True).translate(center)


def rounded_box(width, height, radius, z0, z1, xy):
    section = m.CrossSection.square((width - 2*radius, height - 2*radius), True)
    return section.offset(radius, quality=48).extrude(z1-z0).translate((xy[0], xy[1], z0))


def mock_components(plug_length):
    """Conservative envelopes in assembly coordinates, independent of SCAD."""
    if plug_length not in (24, 35):
        raise ValueError("mock plug length must be 24 or 35 mm")
    holes = [m.Manifold.cylinder(20, 1.6, quality=48).translate((x, y, 0))
             for x in (-23.95, 23.95) for y in (3.5, 98)]
    pcb = rounded_box(54.5, 101.5, 3.5, 4.2, 5.8, (0, 50.75))
    pcb = m.Manifold.batch_boolean([pcb, *holes], m.OpType.Subtract)
    parts = box((52.5, 99.5, 4.7), (0, 50.75, 8.15))
    # The switch and screw-hole clear zones are not dimensioned in S1; use
    # 5 mm diameter around BOOT/RESET and retain the through-hole clearance.
    switch_zones = [m.Manifold.cylinder(5, 2.5, quality=48).translate((x, y, 5.7))
                    for x, y in ((-13.70, 3.26), (13.73, 3.26))]
    parts = m.Manifold.batch_boolean([parts, *holes, *switch_zones], m.OpType.Subtract)
    plug = box((12.35, plug_length, 6.5), (0, -plug_length/2, 7.4))
    # Tangent to the plug, bend towards +z through 105 degrees until parallel
    # to the sloping desk, then continue 50 mm towards the back.
    angle = math.radians(105)
    points = [(0, -plug_length-8*math.sin(t), 7.4+8*(1-math.cos(t)))
              for t in np.linspace(0, angle, 25)]
    y, z = points[-1][1:]
    points.append((0, y+50*math.sin(math.radians(15)), z+50*math.cos(math.radians(15))))
    balls = [m.Manifold.sphere(2.5, quality=24).translate(p) for p in points]
    segments = [(a+b).hull() for a, b in zip(balls, balls[1:])]
    cable = m.Manifold.batch_boolean(segments, m.OpType.Add) - plug
    return {
        'pcb': pcb,
        'glass': box((54.5, 83, 4.2), (0, 50.75, 2.1)),
        'parts': parts,
        'speaker_connector': box((5.5, 14, 4.7), (30, 27, 8.15)),
        'battery_connector': box((5.5, 13, 4.7), (-30, 41.5, 8.15)),
        'speaker': rounded_box(40, 28, 7, -7, 3, (0, -12)),
        'plug': plug,
        'cable': cable,
        'battery': box((50, 60, 8), (0, 58, 15.5)),
    }


def collision(a, b):
    overlap = a ^ b
    volume = overlap.volume()
    return (volume, overlap.bounding_box()) if volume > 0.05 else None


def desk_plug_limit():
    lean = math.radians(15)
    end = math.radians(105)
    return 39.5 - 8*math.sin(end) - (7.4+8*(1-math.cos(end)))*math.tan(lean) - 2.5/math.cos(lean)


def assembly_solid(path):
    mesh = trimesh.load_mesh(path, process=True)
    if not isinstance(mesh, trimesh.Trimesh) or not mesh.is_watertight or not mesh.is_winding_consistent or mesh.volume <= 0:
        raise ValueError(f'{path}: invalid assembly mesh')
    return m.Manifold(m.Mesh(np.asarray(mesh.vertices, dtype=np.float32),
                             np.asarray(mesh.faces, dtype=np.uint32)))


def find_collisions(pieces, mocks):
    """Check every piece pair and each piece against both plug configurations."""
    errors = []
    def compare(label, left, right):
        result = collision(left, right)
        if result is not None:
            volume, bounds = result
            errors.append(f'C2 {label}: {volume:.3f} mm3 bounds {tuple(round(v, 3) for v in bounds)}')
    for (a, left), (b, right) in itertools.combinations(pieces.items(), 2):
        if {a, b} != {'leg', 'leg-open'}:
            compare(f'{a} / {b}', left, right)
    for length, mock in mocks.items():
        for (a, left), (b, right) in itertools.product(pieces.items(), mock.items()):
            compare(f'{a} / {b} (plug {length} mm)', left, right)
    return errors


def check_collisions(directory):
    names = (*PARTS[1:], 'leg-open')
    pieces = {name: assembly_solid(directory / f'asm-{name}.stl') for name in names}
    errors = find_collisions(pieces, {length: mock_components(length) for length in (24, 35)})
    print(f'C2 desk longest rigid plug: {desk_plug_limit():.3f} mm')
    if not errors:
        print('C2 collisions: OK, all piece pairs and mocks <= 0.05 mm3')
    return errors


def check_print_meshes():
    errors = []
    for name in PARTS:
        path = ROOT / "stl" / f"{name}.stl"
        if not path.is_file():
            errors.append(f"C1 {name}: missing {path}")
            continue
        try:
            mesh = trimesh.load_mesh(path, process=True)
            if not isinstance(mesh, trimesh.Trimesh) or not len(mesh.faces):
                errors.append(f"C1 {name}: not a nonempty mesh")
                continue
            bodies = mesh.split(only_watertight=False)
            if len(bodies) != 1:
                errors.append(f"C1 {name}: {len(bodies)} disconnected bodies")
            if not mesh.is_watertight:
                errors.append(f"C1 {name}: not watertight")
            if not mesh.is_winding_consistent or mesh.volume <= 0:
                errors.append(f"C1 {name}: inconsistent or inward winding")
            if abs(mesh.bounds[0, 2]) > 1e-4:
                errors.append(f"C1 {name}: bottom z={mesh.bounds[0, 2]:.4f}, not 0")
            if np.any(mesh.extents > BED + 1e-4):
                errors.append(f"C1 {name}: extents {mesh.extents} exceed bed {BED}")
            if not any(e.startswith(f"C1 {name}:") for e in errors):
                print(f"C1 {name}: OK, extents {mesh.extents.round(3)} mm")
        except Exception as exc:
            errors.append(f"C1 {name}: failed to load: {exc}")
    return errors


def print_mic_handedness(mesh, name):
    """Probe mic and its mirror on the z=0 print face.

    Assumption: print x is reversed relative to assembly x, print y is
    assembly y; only translation is applied. The fit-test board frame is
    recovered from its four 3.2 mm holes, the front from its outer bounds.
    """
    if name == 'front':
        x0 = float((mesh.bounds[0, 0] + mesh.bounds[1, 0]) / 2)
        y0 = float(mesh.bounds[1, 1] - 105)
    elif name == 'fit-test':
        section = mesh.section(plane_origin=(0, 0, 0.6), plane_normal=(0, 0, 1))
        if section is None:
            raise ValueError('no section through fit-test plate')
        centers = []
        for loop in section.discrete:
            polygon = Polygon(loop[:, :2])
            width, height = np.ptp(loop[:, :2], axis=0)
            if 2.9 <= width <= 3.5 and 2.9 <= height <= 3.5 and 6.5 <= polygon.area <= 9:
                centers.append((polygon.centroid.x, polygon.centroid.y))
        frame = None
        for candidate in itertools.combinations(centers, 4):
            xs = sorted(p[0] for p in candidate)
            ys = sorted(p[1] for p in candidate)
            if (abs(xs[0]-xs[1]) < 0.2 and abs(xs[2]-xs[3]) < 0.2 and
                abs(ys[0]-ys[1]) < 0.2 and abs(ys[2]-ys[3]) < 0.2 and
                abs((xs[2]+xs[3]-xs[0]-xs[1])/2-47.9) < 0.3 and
                abs((ys[2]+ys[3]-ys[0]-ys[1])/2-94.5) < 0.3):
                frame = (sum(xs)/4, (ys[0]+ys[1])/2-3.5)
                break
        if frame is None:
            raise ValueError('four PCB holes not found in fit-test section')
        x0, y0 = frame
    else:
        raise ValueError(f'unsupported print part {name}')
    solid = manifold_mesh(mesh)
    def probe(x):
        cylinder = m.Manifold.cylinder(0.6, 0.4, quality=24).translate((x0+x, y0+97.56, 0.1))
        return (solid ^ cylinder).volume()
    mic, opposite = probe(-17.43), probe(17.43)
    return mic <= 0.05 and opposite >= 0.20, mic, opposite


def mic_obstruction(pieces):
    """Material in the straight 2 mm mic path from face to PCB."""
    probe = m.Manifold.cylinder(6.7, 1, quality=48).translate((17.43, 97.56, -2.5))
    solid = m.Manifold.batch_boolean(list(pieces.values()), m.OpType.Add)
    return (solid ^ probe).volume()


def window_obstruction(front):
    """Material in the full specified active-area prism."""
    probe = box((49.96, 74.44, 2.6), (0, 53.38, -1.3))
    return (front ^ probe).volume()


def axis_cylinder(axis, position, lower, upper, radius):
    cylinder = m.Manifold.cylinder(upper-lower, radius, quality=48)
    if axis == 'z':
        return cylinder.translate((position[0], position[1], lower))
    if axis == 'x':
        return cylinder.rotate((0, 90, 0)).translate((lower, position[0], position[1]))
    raise ValueError(f'unknown axis {axis}')


def screw_test(label, axis, position, shank_range, head_range, first, receiver, obstacles):
    """Clearance and measurable axial pilot engagement for one screw."""
    def cylinder(limits, radius):
        return axis_cylinder(axis, position, *limits, radius)
    head = cylinder(head_range, 2.75)
    shank = cylinder(shank_range, 1.5)
    core = cylinder(shank_range, 1.2)
    errors = []
    def check_clear(name, volume):
        if volume > 0.05:
            errors.append(f'C3 {label}: {name} collision {volume:.3f} mm3')
    check_clear('first part', ((head+shank) ^ first).volume())
    check_clear('receiver core', (core ^ receiver).volume())
    check_clear('receiver head', (head ^ receiver).volume())
    for name, obstacle in obstacles.items():
        check_clear(name, ((head+shank) ^ obstacle).volume())
    engagement = shank ^ receiver
    surface = engagement.to_mesh()
    mesh = trimesh.Trimesh(vertices=surface.vert_properties[:, :3], faces=surface.tri_verts, process=True)
    dimension = 2 if axis == 'z' else 0
    intervals = sorted((float(part.bounds[0, dimension]), float(part.bounds[1, dimension]))
                       for part in mesh.split(only_watertight=False) if abs(part.volume) > 0.001)
    length = 0.0
    end = -float('inf')
    for lower, upper in intervals:
        length += max(0.0, upper-max(lower, end))
        end = max(end, upper)
    if length < 4-1e-6:
        errors.append(f'C3 {label}: thread engagement {length:.3f} mm, needs 4 mm')
    else:
        print(f'C3 {label}: thread engagement {length:.3f} mm')
    return errors


def check_screws(pieces):
    mock = mock_components(24)
    protected = {name: mock[name] for name in ('pcb', 'glass', 'speaker', 'battery')}
    errors = []
    def run(label, axis, position, shank, head, first, receiving, exclude):
        others = {name: solid for name, solid in pieces.items() if name not in exclude}
        errors.extend(screw_test(label, axis, position, shank, head, first, receiving,
                                 {**protected, **others}))
    for x in (-23.95, 23.95):
        for y in (3.5, 98):
            run(f'PCB screw ({x:g},{y:g})', 'z', (x, y), (-0.2, 5.8), (5.8, 8.8),
                mock['pcb'], pieces['front'], {'front'})
    for x in (-31, 31):
        for y in (-22, 95):
            run(f'back screw ({x:g},{y:g})', 'z', (x, y), (12.9, 22.9), (22.9, 25.9),
                pieces['back'], pieces['front'], {'back', 'front'})
    for sign in (-1, 1):
        shank = tuple(sorted((sign*16.5, sign*32.5)))
        head = tuple(sorted((sign*32.5, sign*35.5)))
        for leg_name in ('leg', 'leg-open'):
            run(f'pivot {sign:+d} {leg_name}', 'x', (23, 22.9), shank, head,
                pieces['back'], pieces[leg_name], {'back', 'leg', 'leg-open'})
    return errors


def z_sweep(solid, distance):
    """Exact translational sweep from a mesh's triangular boundary faces."""
    data = solid.to_mesh()
    vertices = data.vert_properties[:, :3].astype(float)
    offset = np.array((0, 0, distance))
    swept = [solid]
    for face in data.tri_verts:
        triangle = vertices[face]
        if abs(np.cross(triangle[1]-triangle[0], triangle[2]-triangle[0])[2]) > 1e-10:
            swept.append(m.Manifold.hull_points(np.vstack((triangle, triangle+offset))))
    return m.Manifold.batch_boolean(swept, m.OpType.Add)


def plunger_check(button, back):
    x, y = -13.70, 3.26
    lower_z = button.bounding_box()[2]
    axis = m.Manifold.cylinder(0.2, 0.5, quality=48).translate((x, y, lower_z))
    alignment = (axis ^ button).volume()
    errors = []
    if alignment < axis.volume()*0.9:
        errors.append(f'C3 BOOT: stem misses axis ({alignment:.3f} mm3)')
    travel = (z_sweep(button, -1) ^ back).volume()
    if travel > 0.05:
        errors.append(f'C3 BOOT: travel obstructed {travel:.3f} mm3')
    flange_zone = box((8, 8, 1.2), (x, y, 19.6))
    stem_zone = m.Manifold.cylinder(1.2, 2, quality=48).translate((x, y, 19.0))
    flange = (button ^ flange_zone) - stem_zone
    if flange.volume() <= 0.05:
        errors.append('C3 BOOT: flange missing')
    else:
        retention = (z_sweep(flange, 7.2) ^ back).volume()
        if retention <= 0.05:
            errors.append(f'C3 BOOT: flange not retained ({retention:.3f} mm3)')
    if not errors:
        print(f'C3 BOOT: axis {alignment:.3f} mm3; travel obstruction {travel:.3f} mm3; flange retained')
    return errors


def keyhole_check(back, x):
    """Clearance of a sliding wall screw plus skin retention at slot end."""
    def capsule(radius, bottom, top):
        a = m.Manifold.cylinder(top-bottom, radius, quality=48).translate((x, 62, bottom))
        b = m.Manifold.cylinder(top-bottom, radius, quality=48).translate((x, 70, bottom))
        return (a+b).hull()
    head = (back ^ capsule(4, 21.8, 24.2)).volume()
    shank = (back ^ capsule(2, 24.3, 26.1)).volume()
    retention_probe = m.Manifold.cylinder(1.8, 4, quality=48).translate((x, 70, 24.3))
    retention = (back ^ retention_probe).volume()
    errors = []
    if head > 0.05 or shank > 0.05:
        errors.append(f'C3 keyhole {x:+g}: head {head:.3f}, shank {shank:.3f} mm3 obstruction')
    if retention <= 0.05:
        errors.append(f'C3 keyhole {x:+g}: head not retained ({retention:.3f} mm3)')
    return errors


def leg_travel(leg, back):
    """Check folded-to-open sweep and the stop about the revised G10 axis."""
    errors = []
    for angle in (0, 5, 10, 15, 20, 25, 29, 32):
        rotated = leg.translate((0, -23, -22.9)).rotate((-angle, 0, 0)).translate((0, 23, 22.9))
        volume = (rotated ^ back).volume()
        if angle <= 29 and volume > 0.05:
            errors.append(f'C3 leg {angle} degrees: collision {volume:.3f} mm3')
        elif angle == 32 and volume <= 0.05:
            errors.append(f'C3 leg stop: only {volume:.3f} mm3 collision at 32 degrees')
    return errors


def overhangs(mesh):
    """Return (unsupported projected width, location) for downward clusters."""
    mask = ((mesh.face_normals[:, 2] < -math.cos(math.radians(45)) - 0.001)
            & (mesh.triangles[:, :, 2].max(axis=1) > 1e-4))
    faces = np.flatnonzero(mask)
    edges = mesh.face_adjacency
    edges = edges[mask[edges[:, 0]] & mask[edges[:, 1]]]
    result = []
    for component in trimesh.graph.connected_components(edges, nodes=faces, min_len=1):
        polygons = [Polygon(mesh.triangles[index, :, :2]) for index in component]
        projection = unary_union([p for p in polygons if p.area > 1e-12])
        if projection.is_empty:
            continue
        rectangle = projection.minimum_rotated_rectangle
        coords = np.asarray(rectangle.exterior.coords)
        sides = np.linalg.norm(np.diff(coords, axis=0), axis=1)
        width = float(sides.min())
        # For rings and concave clusters the envelope spans empty space; use
        # the widest local feature instead of the full rectangle.
        if projection.area < projection.convex_hull.area * 0.99:
            width = 2 * float(shapely.maximum_inscribed_circle(projection, tolerance=0.01).length)
        xyz = mesh.triangles[component].mean(axis=(0, 1))
        result.append((width, tuple(float(v) for v in xyz)))
    return result


def check_overhangs():
    errors = []
    for name in PARTS:
        try:
            mesh = trimesh.load_mesh(ROOT / 'stl' / f'{name}.stl', process=True)
            if not isinstance(mesh, trimesh.Trimesh) or not len(mesh.faces):
                raise ValueError('not a nonempty mesh')
            spans = overhangs(mesh)
            for width, location in spans:
                if width > 12 + 1e-6:
                    errors.append(f'C5 {name}: unsupported span {width:.3f} mm at {tuple(round(v, 3) for v in location)}')
            accepted = [width for width, _ in spans if width <= 12 + 1e-6]
            print(f'C5 {name}: widest accepted bridge {max(accepted, default=0):.3f} mm')
        except Exception as exc:
            errors.append(f'C5 {name}: failed: {exc}')
    return errors


def manifold_mesh(mesh):
    if not mesh.is_watertight or not mesh.is_winding_consistent or mesh.volume <= 0:
        raise ValueError('mesh must be watertight, consistently oriented and positive volume')
    return m.Manifold(m.Mesh(np.asarray(mesh.vertices, dtype=np.float32),
                             np.asarray(mesh.faces, dtype=np.uint32)))


def handedness(assembly, printed):
    """Find an axis-aligned improper isometry, allowing STL rounding error."""
    target = manifold_mesh(printed)
    best = {1: float('inf'), -1: float('inf')}
    for permutation in itertools.permutations(range(3)):
        for signs in itertools.product((-1, 1), repeat=3):
            rotation = np.zeros((3, 3))
            for i, j in enumerate(permutation):
                rotation[i, j] = signs[i]
            determinant = int(round(np.linalg.det(rotation)))
            transformed = assembly.copy()
            matrix = np.eye(4)
            matrix[:3, :3] = rotation
            transformed.apply_transform(matrix)
            if not np.allclose(transformed.extents, printed.extents, atol=0.002, rtol=0):
                continue
            transformed.apply_translation(printed.bounds[0] - transformed.bounds[0])
            source = manifold_mesh(transformed)
            intersection = (source ^ target).volume()
            difference = max(0.0, source.volume() + target.volume() - 2*intersection)
            best[determinant] = min(best[determinant], difference)
            if determinant == -1 and difference < 1:
                return True, best[-1], best[1]
    return False, best[-1], best[1]


def support_margin(polygon, point):
    point = Point(point)
    distance = polygon.boundary.distance(point)
    return distance if polygon.covers(point) else -distance


def balance(pieces):
    """Check desk contact and projected centres of mass in assembly frame."""
    angle = math.radians(15)
    sine, cosine = math.sin(angle), math.cos(angle)
    def height(vertices):
        return (vertices[:, 1] + 39.5)*cosine - vertices[:, 2]*sine
    def project(vertices):
        return np.column_stack((vertices[:, 0], vertices[:, 1]*sine + vertices[:, 2]*cosine))
    errors = []
    contact_points = []
    for name in ('front', 'back', 'leg-open'):
        vertices = np.asarray(pieces[name].vertices)
        distances = height(vertices)
        groups = [('', np.ones(len(vertices), dtype=bool))] if name != 'leg-open' else [
            (' left foot', vertices[:, 0] < -1e-6), (' right foot', vertices[:, 0] > 1e-6)]
        for label, selection in groups:
            if not selection.any():
                errors.append(f'C4 {name}{label}: no vertices')
                continue
            lowest = float(distances[selection].min())
            if abs(lowest) > 0.3:
                errors.append(f'C4 {name}{label or " bottom"}: plane offset {lowest:.3f} mm')
            else:
                print(f'C4 {name}{label or " bottom"}: plane offset {lowest:.3f} mm')
        contacts = vertices[np.abs(distances) <= 0.3]
        if len(contacts):
            contact_points.extend(project(contacts))
    if len(contact_points) < 3:
        return errors + ['C4 support: insufficient desk contacts']
    polygon = MultiPoint(contact_points).convex_hull
    if polygon.geom_type != 'Polygon' or polygon.area <= 0:
        return errors + ['C4 support: degenerate contact polygon']
    masses = [(abs(pieces[name].volume)*0.00124, pieces[name].center_mass)
              for name in ('front', 'speaker-chin', 'back', 'leg-open', 'boot-button')]
    masses += [(60, np.array((0, 50.75, 5))), (15, np.array((0, -12, -2)))]
    for with_battery in (False, True):
        contents = masses + ([(45, np.array((0, 58, 15.5)))] if with_battery else [])
        center = sum(weight * position for weight, position in contents) / sum(weight for weight, _ in contents)
        projected = project(np.asarray([center]))[0]
        margin = support_margin(polygon, projected)
        label = 'with battery' if with_battery else 'without battery'
        message = f'C4 {label}: support margin {margin:.3f} mm'
        if margin < 5:
            errors.append(message)
        else:
            print(message)
    return errors


def check_balance(directory):
    names = ('front', 'speaker-chin', 'back', 'leg-open', 'boot-button')
    pieces = {name: trimesh.load_mesh(directory / f'asm-{name}.stl', process=True) for name in names}
    for name, mesh in pieces.items():
        if not isinstance(mesh, trimesh.Trimesh) or not mesh.is_watertight or mesh.volume <= 0:
            raise ValueError(f'{name}: invalid assembly mesh')
    return balance(pieces)


def same_volume(print_mesh, assembly_mesh, tolerance=0.05):
    """Mirroring changes handedness, but must preserve solid volume in mm³."""
    return abs(abs(print_mesh.volume) - abs(assembly_mesh.volume)) <= tolerance


def check_assembly_volumes(directory):
    errors = []
    for name in PARTS[1:]:
        print_path = ROOT / "stl" / f"{name}.stl"
        assembly_path = directory / f"asm-{name}.stl"
        try:
            printed = trimesh.load_mesh(print_path, process=True)
            assembled = trimesh.load_mesh(assembly_path, process=True)
            if not isinstance(printed, trimesh.Trimesh) or not isinstance(assembled, trimesh.Trimesh):
                raise ValueError("expected a mesh")
            if not same_volume(printed, assembled):
                errors.append(f"C2 {name}: print/assembly volumes differ: "
                              f"{printed.volume:.3f} vs {assembled.volume:.3f} mm3")
            else:
                ok, negative, positive = handedness(assembled, printed)
                if not ok:
                    errors.append(f'C2 {name}: mirrored or unmatched; det -1 difference {negative:.3f} mm3, det +1 difference {positive:.3f} mm3')
                else:
                    print(f'C2 {name}: handedness OK, difference {negative:.3f} mm3')
        except Exception as exc:
            errors.append(f"C2 {name}: volume comparison failed: {exc}")
    return errors


def export_assemblies(directory):
    for name in (*PARTS[1:], "leg-open"):
        subprocess.run([os.environ.get("OPENSCAD", "openscad"),
                        "-D", f'part="asm-{name}"', "-o",
                        str(directory / f"asm-{name}.stl"), "nova-case.scad"],
                       cwd=ROOT, check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--asm", type=Path, help="directory containing assembly STLs")
    args = parser.parse_args()
    errors = check_print_meshes()
    for name in ('fit-test', 'front'):
        try:
            mesh = trimesh.load_mesh(ROOT / 'stl' / f'{name}.stl', process=True)
            ok, mic, opposite = print_mic_handedness(mesh, name)
            message = f'C2 {name}: mic probe {mic:.3f} mm3, opposite {opposite:.3f} mm3'
            if ok:
                print(message)
            else:
                errors.append(message + ' (mirrored or missing mic hole)')
        except Exception as exc:
            errors.append(f'C2 {name}: mic handedness failed: {exc}')
    def check_assembly(directory):
        errors.extend(check_assembly_volumes(directory))
        try:
            errors.extend(check_collisions(directory))
            pieces = {name: assembly_solid(directory / f'asm-{name}.stl')
                      for name in (*PARTS[1:], 'leg-open')}
            volume = mic_obstruction(pieces)
            if volume > 0.05:
                errors.append(f'C3 mic: obstructed by {volume:.3f} mm3')
            else:
                print(f'C3 mic: clear, {volume:.3f} mm3 obstruction')
            volume = window_obstruction(pieces['front'])
            if volume > 0.05:
                errors.append(f'C3 window: obstructed by {volume:.3f} mm3')
            else:
                print(f'C3 window: clear, {volume:.3f} mm3 obstruction')
            for x in (-20, 20):
                errors.extend(keyhole_check(pieces['back'], x))
            errors.extend(leg_travel(pieces['leg'], pieces['back']))
            errors.extend(check_screws(pieces))
            errors.extend(plunger_check(pieces['boot-button'], pieces['back']))
        except Exception as exc:
            errors.append(f'C2: collision test failed: {exc}')
        try:
            errors.extend(check_balance(directory))
        except Exception as exc:
            errors.append(f'C4: balance test failed: {exc}')
    if args.asm is not None:
        check_assembly(args.asm)
    else:
        try:
            with tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                export_assemblies(directory)
                check_assembly(directory)
        except (OSError, subprocess.CalledProcessError) as exc:
            errors.append(f"C2: assembly export failed: {exc}")
    errors.extend(check_overhangs())
    for error in errors:
        print(error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
