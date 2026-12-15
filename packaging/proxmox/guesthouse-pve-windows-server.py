"""Read Windows Server image metadata from local installation media."""

import argparse
from pathlib import Path
import re
from select import select
import shutil
from struct import unpack_from
import subprocess
import sys
from time import monotonic
from xml.etree import ElementTree


INSTALL_IMAGES = {"sources/install.wim", "sources/install.esd"}
X64 = "9"  # WIM architecture code for AMD64.
MAX_XML_SIZE = 64 << 20
MISSING_7ZIP = 3
IMAGE_INDEX = re.compile(r"[1-9][0-9]{0,8}")
SERVER_MODES = {"server": "Desktop Experience", "server core": "Server Core"}
SERVER_EDITION = re.compile(
    r"Server(?:Standard|Datacenter|Enterprise|Foundation|Essentials|Web|Solution)"
    r"(?:AzureEdition)?(?:Eval)?(?:Cor)?", re.IGNORECASE
)
SERVER_2025_EDITIONS = {
    "serverstandard": "Windows Server 2025 Standard",
    "serverstandardeval": "Windows Server 2025 Standard Evaluation",
    "serverdatacenter": "Windows Server 2025 Datacenter",
    "serverdatacentereval": "Windows Server 2025 Datacenter Evaluation",
}


def install_image(archive, iso):
    listing = subprocess.run(
        [archive, "l", "-slt", "-sccUTF-8", "--", str(iso)],
        stdin=subprocess.DEVNULL, capture_output=True, check=True,
        encoding="utf-8", errors="replace", timeout=60,
    ).stdout
    header, separator, entries = listing.partition("\n----------\n")
    if not separator or {"Type = Iso", "Type = Udf"}.isdisjoint(header.splitlines()):
        raise ValueError("File is not a readable ISO or UDF disc image.")
    members = [line.removeprefix("Path = ") for line in entries.splitlines()
               if line.startswith("Path = ")]
    matches = [member for member in members if member.casefold() in INSTALL_IMAGES]
    if len(matches) != 1:
        raise ValueError("Expected one sources/install.wim or sources/install.esd on the disc.")
    return matches[0]


def read_bytes(stream, size, deadline, *, keep=True):
    data = bytearray()
    while size:
        ready, _, _ = select([stream], [], [], max(0, deadline - monotonic()))
        if not ready or monotonic() >= deadline:
            raise ValueError("Reading Windows image metadata timed out.")
        chunk = stream.read(min(size, 1 << 20))
        if not chunk:
            raise ValueError("Windows image ended before its metadata could be read.")
        size -= len(chunk)
        if keep:
            data.extend(chunk)
    return bytes(data)


def image_metadata(archive, iso, member, disc_size):
    # As in Guesthouse's ISO reader, stream only as far as the XML resource.
    with subprocess.Popen(
        [archive, "x", "-so", "-spd", "--", str(iso), member],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0,
    ) as process:
        try:
            deadline = monotonic() + 180
            header = read_bytes(process.stdout, 208, deadline)
            if not header.startswith(b"MSWIM\0\0\0"):
                raise ValueError("Install image has no WIM header.")
            size_flags, offset = unpack_from("<QQ", header, 0x48)
            size = size_flags & ((1 << 56) - 1)
            if not 0 < size <= MAX_XML_SIZE or offset < len(header) or offset + size > disc_size:
                raise ValueError("Install image has an invalid WIM XML resource.")
            read_bytes(process.stdout, offset - len(header), deadline, keep=False)
            xml = read_bytes(process.stdout, size, deadline).decode("utf-16-le").lstrip("\ufeff")
        finally:
            process.kill()
    if "<!DOCTYPE" in xml:
        raise ValueError("Unexpected document type in WIM metadata.")
    return ElementTree.fromstring(xml)


def server_editions(metadata):
    if metadata.tag != "WIM":
        raise ValueError("Invalid WIM metadata.")
    editions = {}
    for image in metadata.findall("IMAGE"):
        installation = image.findtext("WINDOWS/INSTALLATIONTYPE", "").strip().casefold()
        edition = image.findtext("WINDOWS/EDITIONID", "").strip()
        mode = SERVER_MODES.get(installation)
        if mode is None and (installation or not SERVER_EDITION.fullmatch(edition)):
            continue

        index = image.get("INDEX", "")
        if not IMAGE_INDEX.fullmatch(index) or int(index) in editions:
            raise ValueError("Invalid or duplicate Windows Server image index.")
        if image.findtext("WINDOWS/ARCH", "").strip() != X64:
            raise ValueError(f"Windows Server image index {index} requires confirmed x64 (AMD64) metadata.")

        setup_name = image.findtext("NAME", "").strip()
        name = image.findtext("DISPLAYNAME", "").strip() or setup_name or edition
        if not name:
            raise ValueError(f"Windows Server image index {index} has no edition name.")
        if mode is None:
            labels = f"{name}\n{setup_name}"
            if edition.casefold().endswith("cor") or re.search(r"\bServer Core\b", labels, re.I):
                mode = "Server Core"
            elif re.search(r"\bDesktop Experience\b", labels, re.I):
                mode = "Desktop Experience"
            else:
                mode = "installation type unknown"
        editions[int(index)] = (name, mode)
    if not editions:
        raise ValueError("No Windows Server editions found in the install image.")
    return editions


def image_index(value):
    if not IMAGE_INDEX.fullmatch(value):
        raise argparse.ArgumentTypeError("expected a positive decimal WIM index of up to 9 digits")
    return int(value)


def metadata_value(element, path):
    fields = element.findall(path)
    if len(fields) != 1 or len(fields[0]) != 0:
        return ""
    return (fields[0].text or "").strip().casefold()


def server_2025_desktop_edition(metadata, index):
    if metadata.tag != "WIM":
        raise ValueError("Invalid WIM metadata.")
    images = metadata.findall("IMAGE")
    if any(not IMAGE_INDEX.fullmatch(image.get("INDEX", "")) for image in images):
        raise ValueError("Invalid WIM image index.")
    matches = [image for image in images if image.get("INDEX") == str(index)]
    if len(matches) != 1:
        raise ValueError(f"Expected exactly one WIM image with index {index}.")

    if len({image.get("INDEX") for image in images}) != len(images):
        raise ValueError("Duplicate WIM image index.")

    label = f"WIM image index {index}"
    sections = matches[0].findall("WINDOWS")
    if len(sections) != 1:
        raise ValueError(f"{label} requires a single WINDOWS metadata section.")
    windows = sections[0]
    if metadata_value(windows, "ARCH") != X64:
        raise ValueError(f"{label} requires confirmed x64 (AMD64) metadata.")
    if len(windows.findall("VERSION")) != 1 or (
        metadata_value(windows, "VERSION/MAJOR"),
        metadata_value(windows, "VERSION/MINOR"),
        metadata_value(windows, "VERSION/BUILD"),
    ) != ("10", "0", "26100"):
        raise ValueError(f"{label} requires Windows Server 2025 version metadata (build 10.0.26100).")
    if metadata_value(windows, "INSTALLATIONTYPE") != "server":
        raise ValueError(f"{label} requires Desktop Experience installation metadata.")
    edition = SERVER_2025_EDITIONS.get(metadata_value(windows, "EDITIONID"))
    if edition is None:
        raise ValueError(f"{label} requires a Windows Server Standard or Datacenter edition (including Evaluation).")
    return edition


def main():
    parser = argparse.ArgumentParser(prog="guesthouse-pve windows-server", allow_abbrev=False,
                                     description="Inspect Windows Server x64 installation media.")
    parser.add_argument("--iso", required=True, type=Path, action="append", help="absolute path to a local ISO file")
    parser.add_argument(
        "--windows-server-index", type=image_index, action="append", metavar="INDEX",
        help="validate only this Windows Server 2025 x64 Desktop Experience image index",
    )
    args = parser.parse_args()
    if len(args.iso) != 1 or len(args.windows_server_index or []) > 1:
        parser.error("give one ISO and at most one Windows Server image index")
    iso = args.iso[0]
    if not iso.is_absolute():
        parser.error("--iso requires an absolute path")
    try:
        if not iso.is_file():
            raise ValueError("ISO path must point to a readable regular file.")
        archive = shutil.which("7z") or shutil.which("7zz")
        if not archive:
            print("Error: 7-Zip (7z or 7zz) is required to inspect Windows Server ISOs. "
                  "Install the 7zip package: apt install 7zip.", file=sys.stderr)
            return MISSING_7ZIP
        member = install_image(archive, iso)
        metadata = image_metadata(archive, iso, member, iso.stat().st_size)
        index = args.windows_server_index[0] if args.windows_server_index else None
        if index is None:
            editions = server_editions(metadata)
        else:
            edition = server_2025_desktop_edition(metadata, index)
            editions = {index: (edition, SERVER_MODES["server"])}
    except subprocess.CalledProcessError:
        print("Error: 7-Zip could not list the disc image.", file=sys.stderr)
        return 1
    except subprocess.TimeoutExpired:
        print("Error: Listing the disc image timed out.", file=sys.stderr)
        return 1
    except (OSError, ValueError, ElementTree.ParseError) as error:
        print(f"Error: {error}", file=sys.stderr)
        return 1

    print(f"Windows Server x64 (AMD64) installation media: {member}")
    for index, (name, mode) in sorted(editions.items()):
        # Keep each edition on one line and escape control characters from the ISO.
        name = "".join(char if char.isprintable() else repr(char)[1:-1] for char in name)
        print(f"Index {index}: {name} [{mode}]")
    print("Media metadata check only.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
