import orrery_worker


def test_package_exposes_version() -> None:
    assert orrery_worker.__version__ == "0.1.0"
