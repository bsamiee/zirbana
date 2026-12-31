import inspect
from typing import assert_type
import httpx2
from app_resources.clients.frameworks import Cash, CreateChatStreamTooManyRequestsError, FindLinesNotFoundError, FrameworksClient
from gateway import Server, streamed

# --- [TESTS] ----------------------------------------------------------------------------


def an_operation_states_over_its_path_what_a_call_takes() -> None:
    server = Server(FrameworksClient, httpx2.Response(200, json=[{"article": "pen"}]), httpx2.Response(404, json={"title": "none"}))
    assert [*inspect.signature(FrameworksClient.find_lines).parameters] == ["self", "id", "trace", "tag", "id2", "filter", "session"]
    assert (inspect.getdoc(FrameworksClient.find_lines) or "").startswith("Finds lines of an order.")
    lines = server.client.find_lines(id="a/b", trace="t", tag=("a", "b"), id2=(1, 2), filter={"article": "pen"}, session="x=y")
    assert lines[0].get("article") == "pen"
    path = "/v2/lines/a%2Fb?tag=a&tag=b&id=1,2&filter=%7B%22article%22%3A%22pen%22%7D"
    assert (server.request.method, server.sent[0]) == ("QUERY", path)
    assert [server.request.headers[name] for name in ("trace", "cookie", "accept")] == ["t", "session=x=y", "application/json, application/problem+json"]
    try:
        server.client.find_lines(id="a", trace="t")
    except FindLinesNotFoundError as failure:
        assert failure.body.get("title") == "none"
    else:
        raise AssertionError


def an_answer_counts_by_its_status_before_its_content() -> None:
    server = Server(FrameworksClient, httpx2.Response(204), httpx2.Response(200, json={"up": True}))
    assert_type(server.client.delete_lines_id(id="a"), None)
    assert assert_type(server.client.health(), object) == {"up": True}


def any_content_is_text_where_its_schema_admits_nothing_else() -> None:
    server = Server(FrameworksClient, httpx2.Response(200, json={"name": "ann"}), httpx2.Response(200, text="open"))
    assert server.client.either() == {"name": "ann"}
    assert assert_type(server.client.word(), str) == "open"


def a_schema_admits_null_text_and_cases_as_its_framework_means_them() -> None:
    cash: Cash = {"kind": "cash", "paid": 5}
    answer = {"age": None, "buyer": None, "note": None, "owner": cash, "payment": {"kind": "credit", "number": 7}, "rank": "first"}
    profile = Server(FrameworksClient, httpx2.Response(200, json=answer)).client.read_profile()
    assert_type(profile["age"], int | None)
    assert_type(profile["buyer"], Cash | None)
    assert_type(profile["note"], str | None)
    assert_type(profile["owner"], Cash | None)
    rank, payment = profile["rank"], profile["payment"]
    assert isinstance(rank, str)
    assert assert_type(rank, str) == "first"
    assert (payment["number"] if payment["kind"] == "credit" else payment["paid"]) == 7


def a_field_stands_where_it_is_sent_or_answered_alone() -> None:
    server = Server(FrameworksClient, httpx2.Response(201, json={"id": "7", "name": "ann"}))
    user = server.client.create_user(body={"name": "ann", "password": "hush"})
    assert (user["id"], user["name"], server.sent[1]) == ("7", "ann", b'{"name":"ann","password":"hush"}')


def a_base_with_a_discriminator_is_each_schema_that_extends_it() -> None:
    answer = {"kind": "feline", "lives": 9, "parent": {"kind": "Dog", "tricks": 2}}
    pet = Server(FrameworksClient, httpx2.Response(200, json=answer)).client.get_pet()
    assert (pet["lives"] if pet["kind"] == "feline" else pet["tricks"]) == 9
    parent = pet.get("parent")
    assert parent is not None
    assert (parent["tricks"] if parent["kind"] == "Dog" else parent["lives"]) == 2


def an_item_of_a_stream_has_the_type_its_framework_states() -> None:
    lines = "application/x-ndjson"
    server = Server(FrameworksClient, streamed("7\n", lines), streamed("true\n", lines), *(streamed("data: true\n\n") for _ in range(3)))
    assert assert_type(next(server.client.numbers()), int) == 7
    assert assert_type(next(server.client.marks()), bool) is True
    assert assert_type(next(server.client.texts()).data, str) == "true"
    assert assert_type(next(server.client.flags()).data, bool) is True
    assert assert_type(next(server.client.values()).data, object) is True


def a_stream_beside_a_whole_answer_is_a_call_of_its_own() -> None:
    server = Server(FrameworksClient, httpx2.Response(200, json=7), streamed('data: {"delta":"a"}\n\n'), httpx2.Response(429))
    assert (assert_type(server.client.create_chat(), int), server.request.headers["accept"]) == (7, "application/json")
    assert ([event.data.get("delta") for event in server.client.create_chat_stream()], server.request.headers["accept"]) == (["a"], "text/event-stream")
    try:
        next(server.client.create_chat_stream())
    except CreateChatStreamTooManyRequestsError as failure:
        assert_type(failure.body, None)
    else:
        raise AssertionError


def misuse(orders: FrameworksClient) -> None:
    orders.create_user(body={"name": "ann", "password": "hush"})["password"]  # ty: ignore[invalid-typed-dict-key]


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

an_operation_states_over_its_path_what_a_call_takes()
an_answer_counts_by_its_status_before_its_content()
any_content_is_text_where_its_schema_admits_nothing_else()
a_schema_admits_null_text_and_cases_as_its_framework_means_them()
a_field_stands_where_it_is_sent_or_answered_alone()
a_base_with_a_discriminator_is_each_schema_that_extends_it()
an_item_of_a_stream_has_the_type_its_framework_states()
a_stream_beside_a_whole_answer_is_a_call_of_its_own()
