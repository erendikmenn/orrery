"""Keep authentication fixture values out of pytest's argument/local reprs."""


class SecretText(str):
    """A header-compatible string whose repr is safe in failure diagnostics.

    Transport code still receives the original string. This protects fixture
    diagnostics, not arbitrary string formatting or serialization.
    """

    def __repr__(self) -> str:
        return "SecretText([redacted])"
