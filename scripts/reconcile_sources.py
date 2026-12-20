"""Compare tracked implementation files with pinned upstream archives without running them."""
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def get(url, dest, digest=None):
    subprocess.run(['curl', '-fsSL', '--retry', '3', '--max-time', '180', url, '-o', str(dest)], check=True)
    if digest and hashlib.sha256(dest.read_bytes()).hexdigest() != digest:
        raise ValueError(f'Checksum mismatch for {dest.name}')


def source_tree(path):
    return {str(p.relative_to(path)): hashlib.sha256(p.read_bytes()).hexdigest()
            for d in ('src', 'c-kernels', 'build.rs')
            for p in ([path/d] if d == 'build.rs' else (path/d).rglob('*'))
            if p.is_file() and not p.is_symlink()}


def compare(label, before, after):
    changed = sorted(k for k in before.keys() & after.keys() if before[k] != after[k])
    removed = sorted(before.keys() - after.keys())
    added = sorted(after.keys() - before.keys())
    print('COMPARE', label, len(before), len(after), 'equal' if before == after else 'different',
          'changed', len(changed), 'old-only', len(removed), 'new-only', len(added))
    for key, names in [('delta', changed), ('old', removed), ('new', added)]:
        if names:
            print('FILES', label, key, ' '.join(names))


def main():
    pins = json.loads((HERE/'release-revisions.json').read_text())
    versions = json.loads((HERE/'release-archives.json').read_text())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for repo, ref in pins.items():
            dest = root/(repo + '.tar.gz')
            get(f'https://codeload.github.com/RecursiveIntell/{repo}/tar.gz/{ref}', dest)
            with tarfile.open(dest) as tar:
                tar.extractall(root/'git' / repo, filter='data')
            (root/'git'/repo/f'{repo}-{ref}').rename(root/repo)
        for name, (version, sha) in versions.items():
            pkg = f'{name}-{version}'
            dest = root/(pkg + '.crate')
            get(f'https://static.crates.io/crates/{name}/{pkg}.crate', dest, sha)
            with tarfile.open(dest) as tar:
                tar.extractall(root/'crates'/name, filter='data')
            release = source_tree(root/'crates'/name/pkg)
            if not release:
                raise ValueError(f'No source for {name}')
            print('ARCHIVE', pkg, sha, len(release))
            project = {'poly-kv': 'poly-kv/crates/poly-kv', 'quant-codec-core': 'poly-kv/crates/quant-codec-core',
                       'ri-agent-graph': 'agent-graph'}.get(name, name)
            local = source_tree(ROOT/project)
            if local:
                compare(name+'/registry-to-Libraries', release, local)
            for target, folder in [('standalone', root/name), ('Gloss', root/'Gloss/src-tauri/vendor'/project),
                                   ('proveKV', root/'proveKV'/name)]:
                if target == 'Gloss' and name == 'poly-kv':
                    folder = root/'Gloss/src-tauri/vendor/poly-kv'
                if target == 'standalone' and name == 'ri-agent-graph':
                    folder = folder/'agent-graph'
                tree = source_tree(folder)
                if tree:
                    compare(name+'/registry-to-'+target, release, tree)
                    if local:
                        compare(name+'/'+target+'-to-Libraries', tree, local)


if __name__ == '__main__':
    main()
