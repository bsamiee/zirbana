from pages.page import page


async def app(scope, receive, send):
    if scope["type"] == "http":
        await send({"type": "http.response.start", "status": 200, "headers": [(b"content-length", str(len(page)).encode())]})
        await send({"type": "http.response.body", "body": page.encode()})
