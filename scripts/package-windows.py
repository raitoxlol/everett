"""Package the Windows release with a checksum shared by CI and the installer."""
import hashlib
from pathlib import Path
import sys
import zipfile


PACKAGE = "everett-x86_64-pc-windows-msvc"


def package(executable: Path, output: Path) -> Path:
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"{PACKAGE}.zip"
    root = Path(__file__).resolve().parent.parent
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as zipped:
        zipped.write(executable, f"{PACKAGE}/everett.exe")
        for filename in ("LICENSE", "README.md"):
            zipped.write(root / filename, f"{PACKAGE}/{filename}")
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_suffix(".zip.sha256").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
    return archive


if __name__ == "__main__":
    package(Path(sys.argv[1]), Path(sys.argv[2]))
