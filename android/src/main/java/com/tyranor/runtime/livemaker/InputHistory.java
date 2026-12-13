package com.tyranor.runtime.livemaker;

import java.nio.charset.StandardCharsets;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Immutable replay input shared by the Activity, checkpoint worker, and JNI evaluator.
 *
 * <p>The history is a persistent chain of already-encoded JSON actions. Appending copies no
 * existing action text (the previous history is shared), so building the maximum 4096-input
 * history stays linear instead of repeatedly copying a growing string. The flattened JSON
 * array is produced once on demand and cached for the JNI call, the Bundle, and slot saves.
 */
final class InputHistory {
    static final int MAX_INPUTS = 4096;
    static final int MAX_BYTES = 128 * 1024;
    static final int MAX_FIELDS = 32;
    static final int MAX_FIELD_BYTES = 4096;
    static final InputHistory EMPTY = new InputHistory(null, null, 0, 0);

    private final InputHistory previous;
    /** One encoded JSON array element, or null for the empty history. */
    private final String action;
    final int size;
    /** UTF-8 bytes of every action plus their separating commas, excluding the brackets. */
    private final int payload;
    private volatile byte[] encoded;

    private InputHistory(InputHistory previous, String action, int size, int payload) {
        this.previous = previous;
        this.action = action;
        this.size = size;
        this.payload = payload;
    }

    InputHistory append(int action) throws JSONException {
        if (action < -1) throw new JSONException("Invalid input action");
        return append(Integer.toString(action));
    }

    InputHistory submit(String[] fields) throws JSONException {
        if (fields.length > MAX_FIELDS) {
            throw new JSONException("Invalid number of input fields");
        }
        int fieldBytes = 0;
        for (String field : fields) {
            int length = fieldBytes(field);
            if (length < 0) throw new JSONException("Invalid text input");
            fieldBytes += length;
        }
        // A text submission can legitimately approach MAX_BYTES on its own. Reject the
        // encoded form before allocating it when even the raw fields cannot fit.
        long lowerBound = (long) payload + (size == 0 ? 0 : 1) + 10L + 3L * fields.length
                + fieldBytes + 2L;
        if (lowerBound > MAX_BYTES) throw new JSONException("Input history too long");
        JSONArray values = new JSONArray();
        for (String field : fields) values.put(field);
        return append(new JSONObject().put("text", values).toString());
    }

    InputHistory cancel() throws JSONException {
        return append("{\"cancel\":true}");
    }

    InputHistory slider(String name, int value) throws JSONException {
        if (name == null || name.isEmpty() || fieldBytes(name) < 0) {
            throw new JSONException("Invalid slider name");
        }
        return append(new JSONObject().put("slider", name).put("value", value).toString());
    }

    InputHistory link(int linkIndex) throws JSONException {
        if (linkIndex < 0) {
            throw new JSONException("Invalid text link index");
        }
        return append(new JSONObject().put("link", linkIndex).toString());
    }

    private InputHistory append(String action) throws JSONException {
        int length = action.getBytes(StandardCharsets.UTF_8).length;
        int revised = payload + (size == 0 ? 0 : 1) + length;
        if (size == MAX_INPUTS || revised + 2 > MAX_BYTES) {
            throw new JSONException("Input history too long");
        }
        return new InputHistory(this, action, size + 1, revised);
    }

    byte[] bytes() {
        byte[] result = encoded;
        if (result == null) {
            result = encode();
            encoded = result;
        }
        return result;
    }

    private byte[] encode() {
        String[] actions = new String[size];
        int index = size;
        for (InputHistory node = this; node.action != null; node = node.previous) {
            actions[--index] = node.action;
        }
        StringBuilder json = new StringBuilder(payload + 2);
        json.append('[');
        for (int i = 0; i < actions.length; i++) {
            if (i > 0) json.append(',');
            json.append(actions[i]);
        }
        json.append(']');
        return json.toString().getBytes(StandardCharsets.UTF_8);
    }

    JSONArray toJson() throws JSONException {
        return new JSONArray(new String(bytes(), StandardCharsets.UTF_8));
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
        int count = actions.length();
        if (count > MAX_INPUTS) throw new JSONException("Input history too long");
        InputHistory history = EMPTY;
        int payload = 0;
        for (int i = 0; i < count; i++) {
            Object action = actions.get(i);
            String encoded;
            if (action instanceof Integer) {
                int button = (Integer) action;
                if (button < -1) throw new JSONException("Invalid action");
                encoded = Integer.toString(button);
            } else {
                if (numericOnly || !(action instanceof JSONObject)) {
                    throw new JSONException("Invalid action");
                }
                JSONObject object = (JSONObject) action;
                if (object.length() == 1 && Boolean.TRUE.equals(object.opt("cancel"))) {
                    encoded = "{\"cancel\":true}";
                } else if (object.length() == 1 && object.has("text")) {
                    JSONArray fields = object.optJSONArray("text");
                    if (fields == null || fields.length() > MAX_FIELDS) {
                        throw new JSONException("Invalid text submission");
                    }
                    for (int field = 0; field < fields.length(); field++) {
                        Object value = fields.get(field);
                        if (!(value instanceof String) || fieldBytes((String) value) < 0) {
                            throw new JSONException("Invalid text input");
                        }
                    }
                    encoded = object.toString();
                } else if (object.length() == 2 && object.has("slider") && object.has("value")) {
                    Object sliderName = object.opt("slider");
                    Object sliderValue = object.opt("value");
                    if (!(sliderName instanceof String) || ((String) sliderName).isEmpty()
                            || fieldBytes((String) sliderName) < 0
                            || !(sliderValue instanceof Integer)) {
                        throw new JSONException("Invalid slider action");
                    }
                    encoded = object.toString();
                } else if (object.length() == 1 && object.has("link")) {
                    Object linkValue = object.opt("link");
                    if (!(linkValue instanceof Integer) || (Integer) linkValue < 0) {
                        throw new JSONException("Invalid link action");
                    }
                    encoded = object.toString();
                } else {
                    throw new JSONException("Invalid action members");
                }
            }
            payload += (history.size == 0 ? 0 : 1)
                    + encoded.getBytes(StandardCharsets.UTF_8).length;
            if (payload + 2 > MAX_BYTES) throw new JSONException("Input history too large");
            history = new InputHistory(history, encoded, history.size + 1, payload);
        }
        return history;
    }

    static boolean validField(String value) {
        return fieldBytes(value) >= 0;
    }

    /** Returns the UTF-8 length of a valid field, or -1 when it breaks the contract. */
    private static int fieldBytes(String value) {
        if (value == null || value.length() > MAX_FIELD_BYTES) return -1;
        if (!StandardCharsets.UTF_8.newEncoder().canEncode(value)) return -1;
        int length = value.getBytes(StandardCharsets.UTF_8).length;
        return length <= MAX_FIELD_BYTES ? length : -1;
    }
}
