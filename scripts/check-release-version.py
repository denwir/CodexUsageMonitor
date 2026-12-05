"""Validate release tags before building or publishing."""
import pathlib
import sys
import tomllib

root = pathlib.Path(__file__).resolve().parents[1]
with (root / "Cargo.toml").open("rb") as stream:
    package = tomllib.load(stream)["package"]
with (root / "Cargo.lock").open("rb") as stream:
    packages = tomllib.load(stream)["package"]
version = package["version"]
locked = [p["version"] for p in packages if p["name"] == package["name"] and "source" not in p]
if locked != [version]:
    sys.exit("Cargo.lock version does not match Cargo.toml")
if len(sys.argv) != 2 or sys.argv[1] != "v" + version:
    sys.exit(f"Expected tag v{version}")
print(f"Validated v{version}")
