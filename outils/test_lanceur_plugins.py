"""Exerce Plugins.cmd avec Python 3.10+ sur Windows ou sous Wine."""
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
import argparse
import os
import shutil
import subprocess
from test_plugins import check, install, parse_html, signatures


def exercise(edition, wine):
    def win(path):
        return 'Z:' + str(path).replace('/', '\\') if wine else str(path)

    def launch(*args, expected=1):
        command = ([str(wine)] if wine else []) + ['cmd.exe', '/d', '/c', 'Plugins.cmd', *map(win, args)]
        with TemporaryFile() as keyboard, TemporaryFile() as log:
            keyboard.write(b" \r\n")
            keyboard.seek(0)
            result = subprocess.run(command, cwd=app, stdin=keyboard, stdout=log, stderr=log, timeout=45,
                                    env=dict(os.environ, RANDOM='25'))
            log.seek(0)
            assert result.returncode == expected, (command, result.returncode, log.read()[-500:])

    with TemporaryDirectory() as td:
        root = Path(td)
        app = root / "Édition & essais !"
        app.mkdir()
        data, truth = install(root / "Données & plugins !")
        before = signatures(data)
        shutil.copyfile(edition / 'Plugins.cmd', app / 'Plugins.cmd')
        launch(data)
        shutil.copyfile(edition / 'fnv_rengine.exe', app / 'fnv_rengine.exe')
        launch()
        launch(data, data)
        launch(data / 'Absent')
        empty = root / 'Vide'
        empty.mkdir()
        launch(empty)
        assert not list(app.glob("*.html"))
        existing = app / 'plugins-1.html'
        existing.write_bytes(b"rapport existant")
        for _ in range(2):
            launch(data, expected=0)
        assert existing.read_bytes() == b"rapport existant"
        reports = sorted(path for path in app.glob('plugins-*.html') if path != existing)
        assert [path.name for path in reports] == ['plugins-2.html', 'plugins-3.html']
        assert reports[0].read_bytes() == reports[1].read_bytes()
        check(parse_html(reports[0]), truth)
        assert signatures(data) == before
    print("Plugins.cmd vérifié avec accents, espaces, & et !, deux rapports identiques et cinq refus attendus.")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dossier", type=Path, help="Dossier extrait du kit Windows")
    parser.add_argument("--wine", type=Path, help="Chemin de wine64 pour un test sous Linux")
    opts = parser.parse_args()
    exercise(opts.dossier.resolve(strict=True), opts.wine)
