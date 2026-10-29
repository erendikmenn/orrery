"""Workspace-scoped reads and header refusal outcomes, independent of auth code."""

from uuid import UUID


def header_status(key_workspace: str, header: str | None, *, langsmith: bool) -> int:
    """C3 makes omission distinct from an invalid supplied header.

    Spec: langsmith-compat.md#21-headers-the-sdks-send
    """
    if header is None:
        return 200
    try:
        UUID(header)
    except ValueError:
        return 403 if langsmith else 400
    return 200 if header == key_workspace else 403


def visible_ids(owner: str, resources: dict[tuple[str, str], str]) -> set[str]:
    """Spec: data-model.md#2-tenancy-keys"""
    return {identity for workspace, identity in resources if workspace == owner}
