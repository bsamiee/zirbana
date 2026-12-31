from collections.abc import Callable
import httpx2

# --- [FIXTURES] -------------------------------------------------------------------------


class Connected:
    url = "http://localhost/"
    authority = None


class Server[Caller]:
    """Server that gives its answers in turn to one client and keeps the last request."""

    def __init__(self, caller: Callable[..., Caller], *answers: httpx2.Response) -> None:
        self.answers = iter(answers)
        self.transport = httpx2.MockTransport(self.answer)
        self.client = caller(Connected(), http=httpx2.Client(transport=self.transport))
        self.request = httpx2.Request("GET", "http://localhost")

    def answer(self, request: httpx2.Request) -> httpx2.Response:
        self.request = request
        return next(self.answers)

    @property
    def sent(self) -> tuple[str, bytes, str | None]:
        return self.request.url.raw_path.decode(), self.request.content, self.request.headers.get("content-type")


def streamed(text: str, media_type: str = "text/event-stream") -> httpx2.Response:
    return httpx2.Response(200, headers={"content-type": media_type}, content=text.encode())
