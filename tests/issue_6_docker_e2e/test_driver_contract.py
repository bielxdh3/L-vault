from pathlib import Path


DRIVER = Path(__file__).with_name("driver.py")


def test_restore_summary_reports_unlinked_backup_manifest():
    source = DRIVER.read_text(encoding="utf-8")

    assert '"backup_manifest": drill["evidence"]["backup_manifest"]["status"]' in source
