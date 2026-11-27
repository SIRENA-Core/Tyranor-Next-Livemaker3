package com.tyranor.runtime.livemaker;

import java.nio.charset.StandardCharsets;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Immutable replay input shared by the Activity, checkpoint worker, and JNI evaluator. */
final class InputHistory {
    static final int MAX_INPUTS = 4096;
    static final int MAX_BYTES = 128 * 1024;
    static final int MAX_FIELDS = 32;
    static final int MAX_FIELD_BYTES = 4096;
    static final InputHistory EMPTY = new InputHistory("[]", 0);

    private final String json;
    private final byte[] bytes;
    final int size;

    private InputHistory(String json, int size) {
        this.json = json;
        this.bytes = json.getBytes(StandardCharsets.UTF_8);
        this.size = size;
    }

    InputHistory append(int action) throws JSONException {
        if (action < -1) throw new JSONException("Invalid input action");
        return append(Integer.toString(action));
    }

    InputHistory submit(String[] fields) throws JSONException {
        if (fields.length == 0 || fields.length > MAX_FIELDS) {
            throw new JSONException("Invalid number of input fields");
        }
        JSONArray values = new JSONArray();
        for (String field : fields) {
            if (!validField(field)) throw new JSONException("Invalid text input");
            values.put(field);
        }
        return append(new JSONObject().put("text", values).toString());
    }

    InputHistory cancel() throws JSONException {
        return append("{\"cancel\":true}");
    }

    private InputHistory append(String action) throws JSONException {
        if (size == MAX_INPUTS || bytes.length + (size == 0 ? 0 : 1)
                + action.getBytes(StandardCharsets.UTF_8).length > MAX_BYTES) {
            throw new JSONException("Input history too long");
        }
        return new InputHistory(json.substring(0, json.length() - 1)
                + (size == 0 ? "" : ",") + action + "]", size + 1);
    }

    byte[] bytes() {
        return bytes;
    }

    JSONArray toJson() throws JSONException {
        return new JSONArray(json);
    }

    static InputHistory restore(byte[] bytes) throws JSONException {
        if (bytes.length > MAX_BYTES) throw new JSONException("Input history too large");
        return decode(new JSONArray(new String(bytes, StandardCharsets.UTF_8)), false);
    }

    static InputHistory fromLegacy(int[] actions) throws JSONException {
        if (actions.length > MAX_INPUTS) throw new JSONException("Input history too long");
        JSONArray values = new JSONArray();
        for (int action : actions) values.put(action);
        return decode(values, true);
    }

    static InputHistory decode(JSONArray actions, boolean numericOnly) throws JSONException {
        if (actions.length() > MAX_INPUTS) throw new JSONException("Input history too long");
        for (int i = 0; i < actions.length(); i++) {
            Object action = actions.get(i);
            if (action instanceof Integer && (Integer) action >= -1) continue;
            if (numericOnly || !(action instanceof JSONObject)) throw new JSONException("Invalid action");
            JSONObject object = (JSONObject) action;
            if (object.length() != 1) throw new JSONException("Invalid action members");
            if (Boolean.TRUE.equals(object.opt("cancel"))) continue;
            JSONArray fields = object.optJSONArray("text");
            if (fields == null || fields.length() == 0 || fields.length() > MAX_FIELDS) {
                throw new JSONException("Invalid text submission");
            }
            for (int field = 0; field < fields.length(); field++) {
                Object value = fields.get(field);
                if (!(value instanceof String) || !validField((String) value)) {
                    throw new JSONException("Invalid text input");
                }
            }
        }
        InputHistory history = new InputHistory(actions.toString(), actions.length());
        if (history.bytes.length > MAX_BYTES) throw new JSONException("Input history too large");
        return history;
    }

    static boolean validField(String value) {
        return value != null && value.length() <= MAX_FIELD_BYTES
                && StandardCharsets.UTF_8.newEncoder().canEncode(value)
                && value.getBytes(StandardCharsets.UTF_8).length <= MAX_FIELD_BYTES;
    }
}
