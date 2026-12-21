"""Serve the disposable, loopback-only gateway trial in an empty private directory."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import socket
from subprocess import Popen, DEVNULL
import time


def wait_for(process, condition):
    for _ in range(400):
        if process.poll() is not None:
            raise RuntimeError('fixture stopped')
        if condition():
            return
        time.sleep(.05)
    raise TimeoutError('fixture did not start')


def listening(port):
    with socket.socket() as sock:
        return sock.connect_ex(('127.0.0.1', port)) == 0


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=15)
        except TimeoutError:
            process.kill()
            process.wait()


def stats(process):
    root = Path('/proc', str(process.pid))
    stat = (root/'stat').read_text().rsplit(')', 1)[1].split()
    ticks = os.sysconf('SC_CLK_TCK')
    memory = next(int(line.split()[1]) for line in (root/'status').read_text().splitlines()
                  if line.startswith('VmHWM:'))
    return dict(cpu_seconds=sum(map(int, stat[11:15]))/ticks, max_rss_kib=memory)


def run(args, stack):
    # Every file below belongs to the one test, never reuse the live config.
    if Path.cwd().stat().st_mode & 0o077 or any(Path('.').iterdir()):
        raise ValueError('start in an empty directory with permissions 0700')
    os.umask(0o077)
    Path('index').symlink_to(args.index.resolve(strict=True), target_is_directory=True)
    Path('render.py').symlink_to(args.renderer.resolve(strict=True))
    for name in ['agent','token']:
        Path(name).write_text('xyz_' + secrets.token_hex(24))
    Path('stage').write_text('live')
    env = dict(PATH=os.environ['PATH'], XYZ_TRIAL_CACHE=args.cache,
               XYZ_RENDER_URL=f'http://127.0.0.1:{args.browser}', XYZ_RENDER='auto',
               XYZ_ALLOW_FETCH='1', XYZ_ALLOW_INDEX='0', XYZ_TOOLS='full',
               XYZ_JOB_DIR=str(Path('jobs').absolute()))
    log = stack.enter_context(open('trial.log','w'))
    binary = Popen([args.server,'--ignored','--exact','latency::serve','--nocapture'],
                   env=env, stdin=DEVNULL, stdout=log, stderr=log)
    stack.callback(stop, binary)
    wait_for(binary, Path('ready').is_file)
    backend, origin = Path('ready').read_text().splitlines()
    for name in ['page.html','ready']:
        dest = args.fixture / name
        with dest.open('xb') as out:
            out.write(Path(name).read_bytes())
        dest.chmod(0o644)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    gateway = Popen([args.edge,'-listen',f'127.0.0.1:{port}','-disable-legacy',
                     '-xyz',f'http://127.0.0.1:{backend}', '-stage-file','stage','-token-file','token'],
                    env={}, stdin=DEVNULL, stdout=log, stderr=log)
    stack.callback(stop, gateway)
    wait_for(gateway, lambda: listening(port))
    Path('ports.tmp').write_text(f'{port}\n{origin}\n')
    Path('ports.tmp').rename('ports')
    deadline = time.monotonic() + 3600
    while time.monotonic() < deadline:
        if binary.poll() is not None or gateway.poll() is not None:
            raise RuntimeError('fixture stopped')
        data = dict(server=stats(binary), edge=stats(gateway))
        Path('metrics.tmp').write_text(json.dumps(data))
        Path('metrics.tmp').replace('metrics')
        if Path('stop').exists():
            break
        time.sleep(.5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['index','server','edge','renderer','fixture']:
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--browser',type=int,required=True)
    parser.add_argument('--cache',choices=['yes','no'],required=True)
    with ExitStack() as stack:
        run(parser.parse_args(), stack)


if __name__ == '__main__':
    main()
