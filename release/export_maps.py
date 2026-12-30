#!/usr/bin/env python3
"""Prepare byte-exact desktop resources and validate selected external maps before publication."""
from pathlib import Path, PurePosixPath
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
DESKTOP_POLICY = ROOT / 'release/desktop-assets.json'
FRONTEND = frozenset(('shared/frontend/poster.webp', 'shared/frontend/loop.webp'))


def export_maps(source: Path, payload: Path, editor: Path) -> None:
    packages = sorted(source.glob('*.placesmap'))
    archived = json.loads((ROOT / 'release/release-projects.json').read_text(encoding='utf8'))['archived_projects']
    archived_names = {row['package'] for row in archived}
    archived_projects = {row['project_id'] for row in archived}
    archived_levels = {identity for row in archived for identity in row['level_ids']}
    if any(package.name in archived_names for package in packages):
        raise ValueError('Archived project packages are excluded from new exports')
    env = dict(os.environ)
    # Validate against the actual exported runtime assets, with isolated state.
    env['PLACES_ASSET_ROOT'] = str(payload)
    expected_ids = []
    with tempfile.TemporaryDirectory(prefix='places-export-state-') as state:
        env['PLACES_STATE_ROOT'] = state
        env['PLACES_CONFIG_ROOT'] = str(Path(state) / 'config')
        env['PLACES_CACHE_ROOT'] = str(Path(state) / 'cache')
        for package in packages:
            result = subprocess.run([str(editor), 'compile', 'validate', str(package), '--json'],
                                    env=env, text=True, capture_output=True, check=True)
            report = json.loads(result.stdout)
            if not report['dependencies_intact']:
                raise ValueError(f"{package.name}: {'; '.join(report['warnings'])}")
            # Native validation above admits the bounded index first. Discovery
            # lists every project member, even with an entry-only Explore row.
            with zipfile.ZipFile(package) as archive:
                if 'project.json' in archive.namelist():
                    index = json.loads(archive.read('project.json'))
                    identities = [level['id'] for level in index['levels']]
                    if index['project']['id'] in archived_projects:
                        raise ValueError(f'{package.name}: archived project is excluded from new exports')
                else:
                    identities = [json.loads(archive.read('manifest.json'))['id']]
                if archived_levels.intersection(identities):
                    raise ValueError(f'{package.name}: archived level is excluded from new exports')
                expected_ids.extend(identities)
            shutil.copyfile(package, payload / 'assets/levels' / package.name)
        # Ordinary player discovery also checks catalog provenance and semantic
        # compatibility. A stale, duplicate or malformed optional map must not
        # silently disappear from an export that explicitly selected it.
        discovered = subprocess.run([str(payload / ('places.exe' if os.name == 'nt' else 'places')), '--list-levels'],
                                    env=env, text=True, capture_output=True, check=True)
        rows = discovered.stdout.splitlines()
        discovered_ids = [row.split('\t', 1)[0] for row in rows]
        if sorted(discovered_ids) != sorted(expected_ids):
            raise ValueError(f'Discovered maps {discovered_ids} differ from selected members {expected_ids}: '
                             f'{discovered.stderr.strip()}')
    print(f'Included {len(packages)} external map package(s)', flush=True)


def stage_asset(root, name):
    path = PurePosixPath(name)
    if (not path.parts or path.is_absolute() or '..' in path.parts
            or path.as_posix() != name or '\\' in name or ':' in name):
        raise ValueError(f'Unsafe desktop asset path: {name}')
    result = root.joinpath(*path.parts)
    if result.resolve() != result:
        raise ValueError(f'Desktop asset is redirected: {name}')
    return result


def verify_frontend(root: Path, policy: Path = DESKTOP_POLICY) -> None:
    """Require the two reviewed media files unchanged, with no live menu payload."""
    rules = json.loads(policy.read_text(encoding='utf-8'))
    media = rules.get('frontend')
    if rules.get('format') != 1 or not isinstance(media, dict) or media.keys() != FRONTEND:
        raise ValueError('Desktop policy must approve exactly the frontend poster and loop')
    root = root.resolve(strict=True)
    if stage_asset(root, 'shared/menu').exists():
        raise ValueError('Retired shared/menu resources are forbidden in desktop payloads')
    directory = stage_asset(root, 'shared/frontend')
    if not directory.is_dir():
        raise ValueError('Missing desktop assets/shared/frontend')
    entries = {path.relative_to(root).as_posix() for path in directory.iterdir()}
    if entries != FRONTEND:
        raise ValueError(f'Unexpected or missing frontend resources: {sorted(entries ^ FRONTEND)}')
    for name, expected in media.items():
        path = stage_asset(root, name)
        if not path.is_file() or path.is_symlink():
            raise ValueError(f'Expected regular frontend resource: {name}')
        digest = hashlib.sha256()
        with path.open('rb') as source:
            for block in iter(lambda: source.read(256 * 1024), b''):
                digest.update(block)
        if digest.hexdigest() != expected:
            raise ValueError(f'Unapproved frontend resource or missing SHA-256: {name}')


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for child in value.values():
            yield from strings(child)
    elif isinstance(value, list):
        for child in value:
            yield from strings(child)


def glb(data):
    if len(data) < 28 or struct.unpack_from('<III', data) != (0x46546c67, 2, len(data)):
        raise ValueError('Expected a GLB 2.0 source for desktop packing')
    size, kind = struct.unpack_from('<II', data, 12)
    start = 28 + size
    if kind != 0x4e4f534a or size % 4 or start > len(data):
        raise ValueError('Invalid GLB JSON chunk')
    if struct.unpack_from('<II', data, start - 8) != (len(data) - start, 0x004e4942):
        raise ValueError('Invalid GLB binary chunk')
    return json.loads(data[20:start - 8]), start


def image_ranges(document, start):
    for image in document.get('images', []):
        view = document['bufferViews'][image['bufferView']]
        if view['buffer'] != 0 or 'uri' in image:
            raise ValueError('Desktop atlas source must be embedded')
        offset = start + view.get('byteOffset', 0)
        yield offset, offset + view['byteLength']


def encode_glb(document, binary):
    text = json.dumps(document, ensure_ascii=True, separators=(',', ':')).encode('ascii')
    text += b' ' * (-len(text) % 4)
    body = bytes(binary) + b'\0' * (-len(binary) % 4)
    start = 28 + len(text)
    return (struct.pack('<IIIII', 0x46546c67, 2, start + len(body), len(text), 0x4e4f534a)
            + text + struct.pack('<II', len(body), 0x004e4942) + body), start


class AssetStore:
    """Store literal bytes or ranges from a confined, content-addressed blob."""

    def __init__(self, root):
        self.root = root
        self.store = stage_asset(root, 'shared/packed')
        self.blobs = {}

    def put(self, data, kind=1):
        key = hashlib.sha256(data).hexdigest()
        if (kind, key) not in self.blobs:
            self.store.mkdir(parents=True, exist_ok=True)
            suffix = 'bin' if kind == 1 else 'glb'
            with (self.store / f'{key}.{suffix}').open('xb') as output:
                output.write(data)
            self.blobs[kind, key] = data
        return kind, key

    def write(self, path, original, parts):
        name = path.relative_to(self.root).as_posix().encode('utf-8')
        if not 1 <= len(parts) <= 32 or not 1 <= len(name) <= 512:
            raise ValueError(f'Asset record exceeds bounds: {path}')
        identity = hashlib.sha256(original).hexdigest().encode('ascii')
        header = b'PLASSET1' + struct.pack('<HHI', len(name), len(parts), len(original))
        records = [header, identity, name]
        rebuilt = []
        for part in parts:
            if isinstance(part, bytes):
                records.extend((struct.pack('<BI', 0, len(part)), part))
                rebuilt.append(part)
            else:
                (kind, key), offset, length = part
                records.extend((struct.pack('<BII', kind, length, offset), key.encode('ascii')))
                value = self.blobs[kind, key][offset:offset + length]
                if len(value) != length:
                    raise ValueError(f'Asset reference is truncated: {path}')
                rebuilt.append(value)
        encoded = b''.join(records)
        if b''.join(rebuilt) != original or len(encoded) >= len(original):
            raise ValueError(f'Asset storage must round-trip exactly and be smaller: {path}')
        path.write_bytes(encoded)


def material_texture_offset(material, offset):
    for key, value in material.items():
        if key.endswith('Texture') and isinstance(value, dict) and 'index' in value:
            value['index'] += offset
        elif isinstance(value, dict):
            material_texture_offset(value, offset)


def pack_elevator(store, paths):
    """Use one real GLB, with one named node and scene per independently loaded part."""
    arrays = 'scenes nodes materials meshes textures images accessors bufferViews samplers buffers'.split()
    bundle = {key: [] for key in arrays}
    bundle.update(asset={'version': '2.0', 'generator': 'Places desktop packager'}, scene=0)
    binary = bytearray()
    parts = []
    atlas = None
    webp = 'EXT_texture_webp'
    for path in paths:
        data = path.read_bytes()
        document, base = glb(data)
        if (set(document) - {'extensionsUsed', 'extensionsRequired'} != set(arrays) | {'asset', 'scene'} or len(document['nodes']) != 1
                or document['scene'] != 0 or document['scenes'][0]['nodes'] != [0]
                or len(document['meshes']) != 1 or len(document['images']) != 1
                or len(document['buffers']) != 1):
            raise ValueError(f'Elevator source no longer matches the four rigid parts: {path}')
        begin, end = next(image_ranges(document, base))
        image = data[begin:end]
        if atlas is None:
            atlas = image
        mime = document['images'][0]['mimeType']
        if mime == 'image/webp':
            if (document.get('extensionsUsed') != [webp] or document.get('extensionsRequired') != [webp]
                    or image[:4] != b'RIFF' or image[8:12] != b'WEBP' or len(image) < 25
                    or struct.unpack_from('<I', image, 4)[0] + 8 != len(image)):
                raise ValueError('Invalid embedded WebP elevator sheet')
            size, = struct.unpack_from('<I', image, 16)
            if size + (size & 1) + 20 != len(image):
                raise ValueError('Invalid elevator sheet chunk length')
            if image[12:16] == b'VP8L' and image[20] == 0x2f:
                bits, = struct.unpack_from('<I', image, 21)
                dimensions = ((bits & 16383) + 1, ((bits >> 14) & 16383) + 1)
            elif (image[12:16] == b'VP8 ' and size >= 10 and not image[20] & 1
                  and image[23:26] == b'\x9d\x01\x2a'):
                width, height = struct.unpack_from('<HH', image, 26)
                dimensions = (width & 16383, height & 16383)
            else:
                raise ValueError('Expected a static WebP elevator atlas')
            bundle.update(extensionsUsed=[webp], extensionsRequired=[webp])
        elif mime == 'image/png' and image[:8] == b'\x89PNG\r\n\x1a\n':
            dimensions = struct.unpack_from('>II', image, 16)
        else:
            raise ValueError('Invalid elevator atlas format')
        if image != atlas or dimensions != (2048, 2048):
            raise ValueError('Elevator parts must share the reviewed atlas')
        binary.extend(b'\0' * (-len(binary) % 4))
        geometry = len(binary)
        binary.extend(data[base:begin])
        # Align the first view after the atlas in the combined GLB. Its old byte
        # offset need not have been aligned after the atlas was replaced.
        tail_views = [base + view.get('byteOffset', 0) - end for view in document['bufferViews']
                      if base + view.get('byteOffset', 0) >= end]
        bridge = -min(tail_views, default=0) % 4
        binary.extend(b'\0' * bridge)
        binary.extend(data[end:])
        parts.append((path, data, base, begin, end, geometry, bridge))
        view_ids = {}
        image_view = document['images'][0]['bufferView']
        for i, item in enumerate(document['bufferViews']):
            if i == image_view:
                continue
            at = base + item.get('byteOffset', 0)
            if not (base <= at < begin and at + item['byteLength'] <= begin
                    or end <= at < len(data) and at + item['byteLength'] <= len(data)):
                raise ValueError(f'Elevator mesh overlaps its atlas: {path}')
            # The old inter-chunk padding stays part of the binary slice.
            item['byteOffset'] = geometry + at - base - (len(atlas) - bridge if at >= end else 0)
            view_ids[i] = len(bundle['bufferViews'])
            bundle['bufferViews'].append(item)
        accessor_offset = len(bundle['accessors'])
        for item in document['accessors']:
            item['bufferView'] = view_ids[item['bufferView']]
            bundle['accessors'].append(item)
        sampler_offset = len(bundle['samplers'])
        bundle['samplers'].extend(document['samplers'])
        texture_offset = len(bundle['textures'])
        for item in document['textures']:
            source = item['extensions'][webp] if mime == 'image/webp' else item
            if source['source'] != 0 or (mime == 'image/webp' and 'source' in item):
                raise ValueError(f'Elevator texture references unexpected image: {path}')
            item['sampler'] += sampler_offset
            bundle['textures'].append(item)
        material_offset = len(bundle['materials'])
        for item in document['materials']:
            material_texture_offset(item, texture_offset)
            bundle['materials'].append(item)
        mesh = document['meshes'][0]
        for primitive in mesh['primitives']:
            primitive['attributes'] = {
                key: value + accessor_offset for key, value in primitive['attributes'].items()
            }
            primitive['indices'] += accessor_offset
            primitive['material'] += material_offset
        bundle['meshes'].append(mesh)
        node = document['nodes'][0]
        if node.get('name') != path.stem or node.get('mesh') != 0 or 'children' in node:
            raise ValueError(f'Elevator part name or root changed: {path}')
        node['mesh'] = len(bundle['nodes'])
        bundle['scenes'].append(dict(name=node['name'], nodes=[node['mesh']]))
        bundle['nodes'].append(node)
    binary.extend(b'\0' * (-len(binary) % 4))
    atlas_offset = len(binary)
    binary.extend(atlas)
    bundle['images'].append(dict(bufferView=len(bundle['bufferViews']), mimeType=mime))
    bundle['bufferViews'].append(dict(buffer=0, byteOffset=atlas_offset, byteLength=len(atlas)))
    bundle['buffers'] = [dict(byteLength=len(binary))]
    packed, base_packed = encode_glb(bundle, binary)
    blob = store.put(packed, kind=2)
    for path, data, base, begin, end, geometry, bridge in parts:
        store.write(path, data, [data[:base], (blob, base_packed + geometry, begin - base),
                                 (blob, base_packed + atlas_offset, len(atlas)),
                                 (blob, base_packed + geometry + begin - base + bridge, len(data) - end)])


def pack_atlases(store, atlas_families):
    families = {}
    for identity, names in atlas_families.items():
        for name in names:
            families.setdefault(name, set()).add(identity)
    for name, expected in sorted(families.items()):
        path = stage_asset(store.root, name)
        data = path.read_bytes()
        document, start = glb(data)
        pieces = []
        previous = 0
        found = set()
        for begin, end in sorted(set(image_ranges(document, start))):
            image = data[begin:end]
            identity = hashlib.sha256(image).hexdigest()
            if identity not in expected:
                continue
            if begin < previous or begin >= end or end > len(data):
                raise ValueError(f'Overlapping or invalid atlas in {name}')
            found.add(identity)
            pieces.extend((data[previous:begin], (store.put(image), 0, len(image))))
            previous = end
        if found != expected:
            raise ValueError(f'Reviewed embedded atlas changed: {name}')
        pieces.append(data[previous:])
        store.write(path, data, pieces)


def prepare_desktop_assets(root, policy):
    """Rewrite only the packager's private resource tree, before native validation."""
    root = root.resolve(strict=True)
    if (root.name != 'assets' or root.parent.name != 'Places'
            or not root.parent.parent.name.startswith(('.places-package-stage.', '.places-windows-stage-'))):
        raise ValueError('Desktop asset preparation needs a private package stage')
    rules = json.loads(policy.read_text(encoding='utf-8'))
    if rules['format'] != 1:
        raise ValueError('Unsupported desktop asset policy')
    protected = set(FRONTEND)
    for path in (root / 'catalog.json', root / 'gameplay.json',
                 root / 'editor/previews.json', root / 'editor/native-previews.json'):
        if path.is_file():
            protected.update(strings(json.loads(path.read_text(encoding='utf-8'))))
    omitted = 0
    for name, identity in rules['exclude'].items():
        path = stage_asset(root, name)
        if name in protected or 'assets/' + name in protected:
            raise ValueError(f'Desktop exclusion is now a runtime or editor input: {name}')
        if path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == identity:
            path.unlink()
            omitted += 1
    store = AssetStore(root)
    if rules['elevator']:
        pack_elevator(store, [stage_asset(root, name) for name in rules['elevator']])
    pack_atlases(store, rules['external_atlases'])
    sheets = [stage_asset(root, name) for name in rules['identical_sheets']]
    if sheets:
        original = sheets[0].read_bytes()
        if any(path.read_bytes() != original for path in sheets[1:]):
            raise ValueError('Fluorescent sheets no longer have identical bytes')
        blob = store.put(original)
        for path in sheets:
            store.write(path, original, [(blob, 0, len(original))])
    verify_frontend(root, policy)
    print(f'Omitted {omitted} loose desktop assets, stored {len(store.blobs)} shared blobs', flush=True)


if __name__ == '__main__':
    try:
        if sys.argv[1:2] == ['--check-frontend']:
            verify_frontend(Path(sys.argv[2]))
        elif sys.argv[1:2] == ['--prepare-assets']:
            prepare_desktop_assets(Path(sys.argv[2]), DESKTOP_POLICY)
        else:
            export_maps(*(Path(argument).resolve() for argument in sys.argv[1:]))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f'package.sh: resource staging failed: {error}', file=sys.stderr)
        sys.exit(2)
