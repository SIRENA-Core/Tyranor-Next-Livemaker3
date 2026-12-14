package com.tyranor.next.livemaker;

import java.util.function.Consumer;

/**
 * Pure-JVM parser for Tyranor Next's {@code SETTINGS_JSON} extra.
 *
 * <p>Missing fields stay {@code null} (use engine defaults). Integer percentages are clamped to
 * {@code 0..100}; invalid types or unknown fields are ignored with a warning. Malformed JSON falls
 * back to {@link #DEFAULTS}.
 */
final class LiveMakerSettings {
    static final LiveMakerSettings DEFAULTS = new LiveMakerSettings(null, null, null, null, null);

    /** 0..100 (higher is faster, 100 = instant), or null to use script timing. */
    final Integer textSpeed;
    /** 0..100 master multiplier for looping/BGM channels, or null (100%). */
    final Integer bgmVolume;
    /** 0..100 master multiplier for one-shot SE/voice channels, or null (100%). */
    final Integer seVolume;
    /** Whether particle/fire/wave/transition effects are enabled, or null (true). */
    final Boolean screenEffects;
    /** Whether the top-right floating game menu button is visible, or null (true). */
    final Boolean menuButton;

    LiveMakerSettings(
            Integer textSpeed,
            Integer bgmVolume,
            Integer seVolume,
            Boolean screenEffects,
            Boolean menuButton) {
        this.textSpeed = textSpeed;
        this.bgmVolume = bgmVolume;
        this.seVolume = seVolume;
        this.screenEffects = screenEffects;
        this.menuButton = menuButton;
    }

    int effectiveTextSpeed() {
        return textSpeed == null ? -1 : textSpeed;
    }

    float bgmScale() {
        return bgmVolume == null ? 1f : bgmVolume / 100f;
    }

    float seScale() {
        return seVolume == null ? 1f : seVolume / 100f;
    }

    boolean effectiveScreenEffects() {
        return screenEffects == null || screenEffects;
    }

    boolean effectiveMenuButton() {
        return menuButton == null || menuButton;
    }

    static LiveMakerSettings parse(String raw, Consumer<String> warn) {
        if (raw == null || raw.trim().isEmpty()) {
            return DEFAULTS;
        }
        try {
            return new Parser(raw, warn).parseObject();
        } catch (IllegalArgumentException error) {
            warn.accept("Ignoring malformed SETTINGS_JSON: " + error.getMessage());
            return DEFAULTS;
        }
    }

    private static int clampPercent(int value) {
        return Math.max(0, Math.min(100, value));
    }

    /** Minimal strict JSON parser for flat settings objects with arbitrary unknown values skipped. */
    private static final class Parser {
        private static final int MAX_DEPTH = 32;
        private final String input;
        private final Consumer<String> warn;
        private int pos;
        private int depth;

        Parser(String input, Consumer<String> warn) {
            this.input = input;
            this.warn = warn;
        }

        LiveMakerSettings parseObject() {
            skipWhitespace();
            expect('{');
            Integer textSpeed = null;
            Integer bgmVolume = null;
            Integer seVolume = null;
            Boolean screenEffects = null;
            Boolean menuButton = null;

            skipWhitespace();
            if (!peek('}')) {
                while (true) {
                    skipWhitespace();
                    String key = readString();
                    skipWhitespace();
                    expect(':');
                    skipWhitespace();
                    Object value = readValue();
                    switch (key) {
                        case "textSpeed":
                            textSpeed = asPercent(key, value);
                            break;
                        case "bgmVolume":
                            bgmVolume = asPercent(key, value);
                            break;
                        case "seVolume":
                            seVolume = asPercent(key, value);
                            break;
                        case "screenEffects":
                            screenEffects = asBoolean(key, value);
                            break;
                        case "menuButton":
                            menuButton = asBoolean(key, value);
                            break;
                        default:
                            break;
                    }
                    skipWhitespace();
                    if (peek(',')) {
                        pos++;
                        continue;
                    }
                    break;
                }
            }
            expect('}');
            skipWhitespace();
            if (pos != input.length()) {
                throw new IllegalArgumentException("Trailing content");
            }
            return new LiveMakerSettings(textSpeed, bgmVolume, seVolume, screenEffects, menuButton);
        }

        private Integer asPercent(String key, Object value) {
            if (value == null) return null;
            if (value instanceof Integer) return clampPercent((Integer) value);
            warn.accept("Ignoring invalid integer setting " + key);
            return null;
        }

        private Boolean asBoolean(String key, Object value) {
            if (value == null) return null;
            if (value instanceof Boolean) return (Boolean) value;
            warn.accept("Ignoring invalid boolean setting " + key);
            return null;
        }

        private Object readValue() {
            if (pos >= input.length()) throw new IllegalArgumentException("Unexpected end");
            char c = input.charAt(pos);
            if (c == '"') return readString();
            if (c == '{') {
                skipObject();
                return new Object();
            }
            if (c == '[') {
                skipArray();
                return new Object();
            }
            if (input.startsWith("true", pos)) {
                pos += 4;
                return Boolean.TRUE;
            }
            if (input.startsWith("false", pos)) {
                pos += 5;
                return Boolean.FALSE;
            }
            if (input.startsWith("null", pos)) {
                pos += 4;
                return null;
            }
            if (c == '-' || (c >= '0' && c <= '9')) {
                return readNumber();
            }
            throw new IllegalArgumentException("Unexpected token at " + pos);
        }

        private Object readNumber() {
            int start = pos;
            if (input.charAt(pos) == '-') pos++;
            int digitsStart = pos;
            while (pos < input.length() && isDigit(input.charAt(pos))) pos++;
            if (pos == digitsStart) throw new IllegalArgumentException("Invalid number");
            boolean floating = false;
            if (pos < input.length() && input.charAt(pos) == '.') {
                floating = true;
                pos++;
                int fracStart = pos;
                while (pos < input.length() && isDigit(input.charAt(pos))) pos++;
                if (pos == fracStart) throw new IllegalArgumentException("Invalid fraction");
            }
            if (pos < input.length() && (input.charAt(pos) == 'e' || input.charAt(pos) == 'E')) {
                floating = true;
                pos++;
                if (pos < input.length() && (input.charAt(pos) == '+' || input.charAt(pos) == '-')) pos++;
                int expStart = pos;
                while (pos < input.length() && isDigit(input.charAt(pos))) pos++;
                if (pos == expStart) throw new IllegalArgumentException("Invalid exponent");
            }
            String token = input.substring(start, pos);
            if (floating) return Double.parseDouble(token);
            try {
                long parsed = Long.parseLong(token);
                if (parsed > Integer.MAX_VALUE) return Integer.MAX_VALUE;
                if (parsed < Integer.MIN_VALUE) return Integer.MIN_VALUE;
                return (int) parsed;
            } catch (NumberFormatException error) {
                return token.startsWith("-") ? Integer.MIN_VALUE : Integer.MAX_VALUE;
            }
        }

        private String readString() {
            expect('"');
            StringBuilder out = new StringBuilder();
            while (pos < input.length()) {
                char c = input.charAt(pos++);
                if (c == '"') return out.toString();
                if (c == '\\') {
                    if (pos >= input.length()) throw new IllegalArgumentException("Unterminated escape");
                    char esc = input.charAt(pos++);
                    switch (esc) {
                        case '"': case '\\': case '/': out.append(esc); break;
                        case 'b': out.append('\b'); break;
                        case 'f': out.append('\f'); break;
                        case 'n': out.append('\n'); break;
                        case 'r': out.append('\r'); break;
                        case 't': out.append('\t'); break;
                        case 'u':
                            if (pos + 4 > input.length()) throw new IllegalArgumentException("Short unicode");
                            out.append((char) Integer.parseInt(input.substring(pos, pos + 4), 16));
                            pos += 4;
                            break;
                        default: throw new IllegalArgumentException("Bad escape");
                    }
                } else if (c < 0x20) {
                    throw new IllegalArgumentException("Control char in string");
                } else {
                    out.append(c);
                }
            }
            throw new IllegalArgumentException("Unterminated string");
        }

        private void skipObject() {
            if (++depth > MAX_DEPTH) throw new IllegalArgumentException("JSON nesting too deep");
            try {
                expect('{');
                skipWhitespace();
                if (!peek('}')) {
                    while (true) {
                        skipWhitespace();
                        readString();
                        skipWhitespace();
                        expect(':');
                        skipWhitespace();
                        readValue();
                        skipWhitespace();
                        if (peek(',')) {
                            pos++;
                            continue;
                        }
                        break;
                    }
                }
                expect('}');
            } finally {
                depth--;
            }
        }

        private void skipArray() {
            if (++depth > MAX_DEPTH) throw new IllegalArgumentException("JSON nesting too deep");
            try {
                expect('[');
                skipWhitespace();
                if (!peek(']')) {
                    while (true) {
                        skipWhitespace();
                        readValue();
                        skipWhitespace();
                        if (peek(',')) {
                            pos++;
                            continue;
                        }
                        break;
                    }
                }
                expect(']');
            } finally {
                depth--;
            }
        }

        private void skipWhitespace() {
            while (pos < input.length()) {
                char c = input.charAt(pos);
                if (c == ' ' || c == '\t' || c == '\r' || c == '\n') pos++;
                else break;
            }
        }

        private boolean peek(char expected) {
            return pos < input.length() && input.charAt(pos) == expected;
        }

        private void expect(char expected) {
            if (!peek(expected)) throw new IllegalArgumentException("Expected " + expected);
            pos++;
        }

        private static boolean isDigit(char c) {
            return c >= '0' && c <= '9';
        }
    }
}
