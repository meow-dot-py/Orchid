//! The Anthropic Messages translation (04-inference §1.2, Phase 7.7): edge
//! cases the end-to-end test in api_v2 doesn't reach.
use orchid::inference::anthropic::{response_text, to_request, StreamTranslator, SIGNED_THINKING};
use serde_json::json;

#[test]
fn request_shapes_tool_results_images_prefill_and_effort() {
    let payload = json!({
        "model": "claude-opus-5-5",
        "max_tokens": 4000,
        "stream": true,
        "temperature": 0.7,
        "top_p": 0.9,
        "presence_penalty": 0.5,
        "reasoning_effort": "none",
        "messages": [
            { "role": "system", "content": "You are Orchid." },
            { "role": "user", "content": [ { "type": "text", "text": "look" }, { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } } ] },
            { "role": "assistant", "content": "", "tool_calls": [
                { "id": "toolu_1", "type": "function", "function": { "name": "view_image", "arguments": "{\"path\":\"a.png\"}" } },
                { "id": "toolu_2", "type": "function", "function": { "name": "calc", "arguments": "not json" } }
            ], SIGNED_THINKING: [ { "type": "redacted_thinking", "data": "xyz" } ] },
            { "role": "tool", "tool_call_id": "toolu_1", "content": "image attached" },
            { "role": "tool", "tool_call_id": "toolu_2", "content": "error" },
            { "role": "user", "content": [ { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,BBBB" } } ] },
            { "role": "assistant", "content": "<think>prefill</think>" }
        ]
    });
    let b = to_request(&payload);
    for gone in ["temperature", "top_p", "presence_penalty", "reasoning_effort"] {
        assert!(b.get(gone).is_none(), "{gone}: {b}");
    }
    assert_eq!(b["output_config"]["effort"], "low", "none maps to low");
    assert_eq!(b["system"][0]["text"], "You are Orchid.");
    let msgs = b["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3, "user, assistant, user (prefill dropped): {msgs:?}");
    assert_eq!(msgs[0]["content"][1], json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } }));
    assert_eq!(msgs[1]["content"][0]["type"], "redacted_thinking", "thinking first, unchanged");
    assert_eq!(msgs[1]["content"][2]["input"], json!({}), "bad JSON arguments become {{}}");
    let last = msgs[2]["content"].as_array().unwrap();
    assert_eq!(last[0]["type"], "tool_result");
    assert_eq!(last[1]["type"], "tool_result");
    assert_eq!(last[2]["type"], "image", "the view_image pixels join the tool results' turn");
}

#[test]
fn stream_translation_stops_and_errors() {
    let mut t = StreamTranslator::default();

    assert!(t.on_event(&json!({ "type": "message_start", "message": { "usage": { "input_tokens": 7 } } })).unwrap().is_empty());
    // Redacted thinking is kept for replay.
    t.on_event(&json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "redacted_thinking", "data": "enc" } })).unwrap();
    t.on_event(&json!({ "type": "content_block_stop", "index": 0 })).unwrap();
    // max_tokens: usage, then finish_reason length.
    let out = t.on_event(&json!({ "type": "message_delta", "delta": { "stop_reason": "max_tokens" }, "usage": { "output_tokens": 3 } })).unwrap();
    assert_eq!(out[0]["usage"]["prompt_tokens"], 7);
    assert_eq!(out[1]["choices"][0]["finish_reason"], "length");
    t.on_event(&json!({ "type": "message_stop" })).unwrap();
    assert!(t.done);
    assert_eq!(t.signed_thinking, vec![json!({ "type": "redacted_thinking", "data": "enc" })]);

    let mut r = StreamTranslator::default();
    let e = r.on_event(&json!({ "type": "message_delta", "delta": { "stop_reason": "refusal", "stop_details": { "explanation": "Not allowed." } } })).unwrap_err();
    assert!(e.message.contains("declined") && e.message.contains("Not allowed."), "{}", e.message);
    let e = r.on_event(&json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } })).unwrap_err();
    assert_eq!(e.code, "quota");

    assert_eq!(response_text(&json!({ "content": [ { "type": "thinking", "thinking": "x" }, { "type": "text", "text": "Hi" } ] })), "Hi");
}
