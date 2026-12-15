"""Offline Windows Server media checks using synthetic WIM metadata."""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
from io import StringIO
from pathlib import Path
import sys
import unittest
from unittest.mock import patch
from xml.etree import ElementTree


path = Path(__file__).resolve().parents[2] / "packaging/proxmox/guesthouse-pve-windows-server.py"
spec = importlib.util.spec_from_file_location("server_media", path)
media = importlib.util.module_from_spec(spec)
spec.loader.exec_module(media)


def image(index=2, edition="ServerStandard", installation="Server", arch="9", build="26100"):
    return f"""<IMAGE INDEX="{index}">
        <DISPLAYNAME>Display label</DISPLAYNAME>
        <WINDOWS>
          <ARCH>{arch}</ARCH><EDITIONID>{edition}</EDITIONID>
          <INSTALLATIONTYPE>{installation}</INSTALLATIONTYPE>
          <VERSION><MAJOR>10</MAJOR><MINOR>0</MINOR><BUILD>{build}</BUILD></VERSION>
        </WINDOWS>
    </IMAGE>"""


class ServerMedia(unittest.TestCase):
    def invoke(self, images, *args):
        argv = ["windows-server", "--iso", str(path), *args]
        metadata = ElementTree.fromstring(f"<WIM>{images}</WIM>")
        stdout, stderr = StringIO(), StringIO()
        with (patch.object(sys, "argv", argv), patch.object(media.shutil, "which", return_value="7z"),
              patch.object(media, "install_image", return_value="sources/install.wim"),
              patch.object(media, "image_metadata", return_value=metadata),
              redirect_stdout(stdout), redirect_stderr(stderr)):
            result = media.main()
        return result, stdout.getvalue(), stderr.getvalue()

    def test_eligible_editions(self):
        for edition, label in [
            ("ServerStandard", "Standard"),
            ("ServerStandardEval", "Standard Evaluation"),
            ("ServerDatacenter", "Datacenter"),
            ("ServerDatacenterEval", "Datacenter Evaluation"),
        ]:
            with self.subTest(edition=edition):
                result, stdout, stderr = self.invoke(
                    image(index=1, installation="Server Core") + image(edition=edition),
                    "--windows-server-index", "2",
                )
                self.assertEqual((result, stderr), (0, ""))
                self.assertIn(f"Index 2: Windows Server 2025 {label} [Desktop Experience]\n", stdout)
                self.assertNotIn("Index 1:", stdout)

    def test_ineligible_metadata(self):
        for images in [
            image(installation="Server Core"),
            image(installation="").replace("Display label", "Windows Server 2025 (Desktop Experience)"),
            image(edition="ServerDatacenterAzureEdition"),
            image(edition="ServerStandardCor"),
            image(edition="Professional", installation="Client"),
            image(arch="12"),
            image(arch=""),
            image(build="20348"),
            image(build=""),
            image().replace("<ARCH>9</ARCH>", "<ARCH>9</ARCH><ARCH>12</ARCH>"),
        ]:
            with self.subTest(images=images):
                result, stdout, stderr = self.invoke(images, "--windows-server-index", "2")
                self.assertEqual((result, stdout), (1, ""))
                self.assertIn("WIM image index 2", stderr)

    def test_missing_or_duplicate_index(self):
        for images in [image(index=1), image() + image(edition="Professional", installation="Client")]:
            with self.subTest(images=images):
                result, stdout, stderr = self.invoke(images, "--windows-server-index", "2")
                self.assertEqual((result, stdout), (1, ""))
                self.assertIn("Expected exactly one WIM image with index 2.", stderr)

    def test_ambiguous_neighbouring_images(self):
        result, stdout, stderr = self.invoke(image(1) + image() + image(1), "--windows-server-index", "2")
        self.assertEqual((result, stdout), (1, ""))
        self.assertIn("Duplicate WIM image index", stderr)

    def test_default_listing_keeps_older_media_and_core(self):
        result, stdout, stderr = self.invoke(
            image(index=1, installation="Server Core", build="20348") + image(build="20348")
        )
        self.assertEqual((result, stderr), (0, ""))
        self.assertEqual(stdout.splitlines(), [
            "Windows Server x64 (AMD64) installation media: sources/install.wim",
            "Index 1: Display label [Server Core]",
            "Index 2: Display label [Desktop Experience]",
            "Media metadata check only.",
        ])

    def test_missing_7zip(self):
        argv = ["windows-server", "--iso", str(path)]
        stdout, stderr = StringIO(), StringIO()
        with (patch.object(sys, "argv", argv), patch.object(media.shutil, "which", return_value=None),
              redirect_stdout(stdout), redirect_stderr(stderr)):
            result = media.main()
        self.assertEqual(result, media.MISSING_7ZIP)
        self.assertEqual(stdout.getvalue(), "")
        self.assertIn("apt install 7zip", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
