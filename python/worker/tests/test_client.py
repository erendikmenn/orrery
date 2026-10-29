import httpx
import pytest
from fake_orrery import JOB_KEY, TOKEN, FakeOrrery, job

from orrery_worker.client import LeaseLost, TransientError, Unauthorized, WorkerClient

# Async tests run on asyncio through anyio's pytest plugin (httpx's
# dependency), so the suite needs no async test plugin of its own.
pytestmark = pytest.mark.anyio


def client(fake: FakeOrrery) -> WorkerClient:
    return WorkerClient("http://orrery/api/v1", TOKEN, "w1", transport=fake.transport())


async def test_leases_parse_and_send_the_token() -> None:
    fake = FakeOrrery(leases=[[job()]])
    api = client(fake)
    leased = await api.lease(["credential_check"], 2, 0, 60)
    assert len(leased) == 1
    assert leased[0].attempt == 1
    assert leased[0].job_key == JOB_KEY
    assert JOB_KEY not in repr(leased[0])
    path, authorization, body = fake.calls[0]
    assert path == "/api/v1/worker/jobs/lease"
    assert authorization == f"Bearer {TOKEN}"
    assert body == {
        "worker_id": "w1",
        "kinds": ["credential_check"],
        "max_jobs": 2,
        "wait_seconds": 0,
        "lease_seconds": 60,
    }
    await api.heartbeat(leased[0], 60)
    await api.fail(leased[0], "x" * 5000, True, 99999.0)
    _, _, failed = fake.calls[-1]
    assert len(failed["error"]) == 2048
    assert failed["retry_after_seconds"] == 3600
    await api.aclose()


async def test_errors_say_what_to_do() -> None:
    leased = (await client(FakeOrrery(leases=[[job()]])).lease(["x"], 1, 0, 60))[0]
    with pytest.raises(LeaseLost):
        await client(FakeOrrery(heartbeat_status=409)).heartbeat(leased, 60)
    with pytest.raises(Unauthorized):
        await client(FakeOrrery(completion_status=401)).complete(leased, {})
    with pytest.raises(TransientError) as error:
        await client(FakeOrrery(lease_errors=[503])).lease(["x"], 1, 0, 60)
    assert error.value.retry_after == 0

    def unreachable(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("refused")

    api = WorkerClient(
        "http://orrery/api/v1", TOKEN, "w1", transport=httpx.MockTransport(unreachable)
    )
    with pytest.raises(TransientError, match="unreachable"):
        await api.lease(["x"], 1, 0, 60)
