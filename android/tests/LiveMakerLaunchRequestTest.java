package com.tyranor.next.livemaker;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import static com.tyranor.next.livemaker.LiveMakerLaunchRequest.PREFIX;

public final class LiveMakerLaunchRequestTest {
    private static final String DIRECTORY = "/storage/emulated/0/Games/sample";

    public static void main(String[] args) {
        Map<String, Object> extras = new HashMap<>(Map.of(
                PREFIX + "PROTOCOL_VERSION", 1,
                PREFIX + "ENGINE", "livemaker",
                PREFIX + "GAME_ID", "content://example/game",
                PREFIX + "GAME_NAME", "Sample",
                PREFIX + "GAME_DIR", DIRECTORY,
                PREFIX + "SETTINGS_JSON", "{\"textSpeed\":80,\"bgmVolume\":60,\"seVolume\":40,\"screenEffects\":false,\"menuButton\":true}",
                PREFIX + "LOCALE", "ja"));
        List<String> warnings = new ArrayList<>();
        LiveMakerLaunchRequest request = parse(extras, warnings);
        equal(DIRECTORY, request.gameDir);
        equal("content://example/game", request.gameId);
        equal("Sample", request.gameName);
        equal("ja", request.locale);
        equal("{\"textSpeed\":80,\"bgmVolume\":60,\"seVolume\":40,\"screenEffects\":false,\"menuButton\":true}",
                request.settingsJson);
        equal(0, warnings.size());

        // Overlong GAME_NAME is ignored with a warning rather than failing launch.
        extras.put(PREFIX + "GAME_NAME", "x".repeat(201));
        warnings.clear();
        equal("", parse(extras, warnings).gameName);
        equal(1, warnings.size());
        extras.put(PREFIX + "GAME_NAME", "Sample");

        // Missing or wrong-typed optional extras do not reject launch.
        extras.remove(PREFIX + "SETTINGS_JSON");
        equal("", parse(extras, warnings).settingsJson);
        extras.put(PREFIX + "SETTINGS_JSON", 42);
        warnings.clear();
        equal("", parse(extras, warnings).settingsJson);
        equal(1, warnings.size());

        // Strict identity / protocol rejections.
        extras.put(PREFIX + "GAME_DIR", 42);
        rejects(extras, LiveMakerLaunchRequest.Error.MISSING_DIRECTORY);
        extras.put(PREFIX + "GAME_DIR", "   ");
        rejects(extras, LiveMakerLaunchRequest.Error.MISSING_DIRECTORY);
        extras.put(PREFIX + "GAME_DIR", DIRECTORY);
        extras.put(PREFIX + "ENGINE", "minori");
        rejects(extras, LiveMakerLaunchRequest.Error.WRONG_ENGINE);
        extras.put(PREFIX + "ENGINE", "livemaker");
        extras.put(PREFIX + "PROTOCOL_VERSION", 2);
        rejects(extras, LiveMakerLaunchRequest.Error.UPDATE_REQUIRED);
        extras.put(PREFIX + "PROTOCOL_VERSION", 0);
        rejects(extras, LiveMakerLaunchRequest.Error.INVALID_VERSION);
        extras.put(PREFIX + "PROTOCOL_VERSION", "1");
        rejects(extras, LiveMakerLaunchRequest.Error.INVALID_VERSION);
        extras.remove(PREFIX + "PROTOCOL_VERSION");
        rejects(extras, LiveMakerLaunchRequest.Error.INVALID_VERSION);

        // SETTINGS_JSON parsing, clamping, unknown field skipping, and malformed fallback.
        warnings.clear();
        LiveMakerSettings parsed = LiveMakerSettings.parse(
                "{\"textSpeed\":150,\"bgmVolume\":-10,\"seVolume\":55,\"screenEffects\":false,\"menuButton\":false,\"future\":{\"nested\":[1,true,null]}}",
                warnings::add);
        equal(100, parsed.textSpeed);
        equal(0, parsed.bgmVolume);
        equal(55, parsed.seVolume);
        equal(false, parsed.screenEffects);
        equal(false, parsed.menuButton);
        equal(0, warnings.size());

        warnings.clear();
        LiveMakerSettings badTypes = LiveMakerSettings.parse(
                "{\"textSpeed\":\"fast\",\"bgmVolume\":12.5,\"seVolume\":null,\"screenEffects\":\"no\",\"menuButton\":1}",
                warnings::add);
        equal(null, badTypes.textSpeed);
        equal(null, badTypes.bgmVolume);
        equal(null, badTypes.seVolume);
        equal(null, badTypes.screenEffects);
        equal(null, badTypes.menuButton);
        equal(4, warnings.size());

        warnings.clear();
        LiveMakerSettings broken = LiveMakerSettings.parse("{broken", warnings::add);
        equal(-1, broken.effectiveTextSpeed());
        equal(1f, broken.bgmScale());
        equal(1f, broken.seScale());
        equal(true, broken.effectiveScreenEffects());
        equal(true, broken.effectiveMenuButton());
        equal(1, warnings.size());

        // Oversized integers clamp cleanly instead of aborting sibling settings; non-object JSON falls back.
        warnings.clear();
        LiveMakerSettings huge = LiveMakerSettings.parse(
                "{\"textSpeed\":99999999999999999999999,\"bgmVolume\":-99999999999999999999999,\"seVolume\":50,\"unknownBig\":1234567890123456789012345}",
                warnings::add);
        equal(100, huge.textSpeed);
        equal(0, huge.bgmVolume);
        equal(50, huge.seVolume);
        equal(0, warnings.size());

        warnings.clear();
        equal(LiveMakerSettings.DEFAULTS, LiveMakerSettings.parse("   ", warnings::add));
        equal(LiveMakerSettings.DEFAULTS, LiveMakerSettings.parse(null, warnings::add));
        equal(0, warnings.size());
        LiveMakerSettings arrayJson = LiveMakerSettings.parse("[1,2,3]", warnings::add);
        equal(LiveMakerSettings.DEFAULTS, arrayJson);
        equal(1, warnings.size());

        // Deeply nested JSON is rejected cleanly without StackOverflowError.
        warnings.clear();
        String deepNested = "{\"x\":" + "[".repeat(1000) + "]".repeat(1000) + "}";
        equal(LiveMakerSettings.DEFAULTS, LiveMakerSettings.parse(deepNested, warnings::add));
        equal(1, warnings.size());

        // Non-string optional GAME_ID / LOCALE are ignored with warnings without rejecting launch.
        extras.put(PREFIX + "PROTOCOL_VERSION", 1);
        extras.put(PREFIX + "SETTINGS_JSON", "{}");
        extras.put(PREFIX + "GAME_ID", 123);
        extras.put(PREFIX + "LOCALE", Boolean.TRUE);
        warnings.clear();
        LiveMakerLaunchRequest coerced = parse(extras, warnings);
        equal("", coerced.gameId);
        equal("", coerced.locale);
        equal(2, warnings.size());

        // Process lifecycle decisions & deterministic 24-char hex GAME_KEY.
        String running = LiveMakerRunningGame.fingerprint(DIRECTORY, "{\"textSpeed\":50}");
        equal(LiveMakerRunningGame.fingerprint(DIRECTORY, null), LiveMakerRunningGame.fingerprint(DIRECTORY, ""));
        equal(LiveMakerRunningGame.Action.START, LiveMakerRunningGame.decide(false, running, running));
        equal(LiveMakerRunningGame.Action.RESUME, LiveMakerRunningGame.decide(true, running, running));
        equal(LiveMakerRunningGame.Action.RESTART, LiveMakerRunningGame.decide(true, null, running));
        equal(LiveMakerRunningGame.Action.RESTART, LiveMakerRunningGame.decide(
                true, running, LiveMakerRunningGame.fingerprint(DIRECTORY + "2", "{\"textSpeed\":50}")));
        equal(LiveMakerRunningGame.Action.RESTART, LiveMakerRunningGame.decide(
                true, running, LiveMakerRunningGame.fingerprint(DIRECTORY, "{\"textSpeed\":80}")));

        String keyA = LiveMakerRunningGame.gameKey(DIRECTORY);
        String keyB = LiveMakerRunningGame.gameKey(DIRECTORY);
        String keyC = LiveMakerRunningGame.gameKey(DIRECTORY + "2");
        equal(24, keyA.length());
        equal(keyA, keyB);
        if (keyA.equals(keyC) || !keyA.matches("[0-9a-f]{24}")) {
            throw new AssertionError("Invalid GAME_KEY derivation: " + keyA);
        }

        System.out.println("LiveMakerLaunchRequestTest: protocol, settings, lifecycle, and gameKey cases passed");
    }

    private static LiveMakerLaunchRequest parse(Map<String, Object> extras, List<String> warnings) {
        return LiveMakerLaunchRequest.parse(extras::get, warnings::add);
    }

    private static void rejects(Map<String, Object> extras, LiveMakerLaunchRequest.Error expected) {
        try {
            parse(extras, new ArrayList<>());
            throw new AssertionError("Expected " + expected);
        } catch (LiveMakerLaunchRequest.InvalidRequest error) {
            equal(expected, error.reason);
        }
    }

    private static void equal(Object expected, Object actual) {
        if (!java.util.Objects.equals(expected, actual)) {
            throw new AssertionError("Expected " + expected + ", got " + actual);
        }
    }
}
