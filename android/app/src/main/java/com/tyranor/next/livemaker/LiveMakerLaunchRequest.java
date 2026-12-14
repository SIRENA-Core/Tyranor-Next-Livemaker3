package com.tyranor.next.livemaker;

import java.util.function.Consumer;
import java.util.function.Function;

/**
 * Transport validation independent of Android so the launch contract can be tested on the JVM.
 * Mirrors Tyranor-Next-Minori's standard protocol v1 (`com.tyranor.next.extra.*`).
 */
final class LiveMakerLaunchRequest {
    static final String PREFIX = "com.tyranor.next.extra.";
    static final String ACTION_RUN = "com.tyranor.next.livemaker.action.RUN";
    static final String ENGINE_ID = "livemaker";
    static final int PROTOCOL_VERSION = 1;
    static final int MAX_GAME_NAME_LENGTH = 200;

    final String gameDir;
    final String gameId;
    final String gameName;
    final String locale;
    final String settingsJson;

    private LiveMakerLaunchRequest(
            String gameDir,
            String gameId,
            String gameName,
            String locale,
            String settingsJson) {
        this.gameDir = gameDir;
        this.gameId = gameId;
        this.gameName = gameName;
        this.locale = locale;
        this.settingsJson = settingsJson;
    }

    enum Error {
        INVALID_VERSION,
        UPDATE_REQUIRED,
        WRONG_ENGINE,
        MISSING_DIRECTORY
    }

    static final class InvalidRequest extends IllegalArgumentException {
        final Error reason;

        InvalidRequest(Error reason) {
            super(reason.name());
            this.reason = reason;
        }
    }

    static LiveMakerLaunchRequest parse(Function<String, Object> read, Consumer<String> warn) {
        Object version = read.apply(PREFIX + "PROTOCOL_VERSION");
        if (!(version instanceof Integer) || (Integer) version < PROTOCOL_VERSION) {
            throw new InvalidRequest(Error.INVALID_VERSION);
        }
        if ((Integer) version > PROTOCOL_VERSION) {
            throw new InvalidRequest(Error.UPDATE_REQUIRED);
        }
        if (!ENGINE_ID.equals(read.apply(PREFIX + "ENGINE"))) {
            throw new InvalidRequest(Error.WRONG_ENGINE);
        }
        String dir = directory(read.apply(PREFIX + "GAME_DIR"));
        String name = optionalString(read, PREFIX + "GAME_NAME", warn);
        if (name.length() > MAX_GAME_NAME_LENGTH) {
            warn.accept("Ignoring overlong GAME_NAME");
            name = "";
        }
        return new LiveMakerLaunchRequest(
                dir,
                optionalString(read, PREFIX + "GAME_ID", warn),
                name,
                optionalString(read, PREFIX + "LOCALE", warn),
                optionalString(read, PREFIX + "SETTINGS_JSON", warn));
    }

    private static String directory(Object value) {
        if (!(value instanceof String) || ((String) value).trim().isEmpty()) {
            throw new InvalidRequest(Error.MISSING_DIRECTORY);
        }
        return (String) value;
    }

    private static String optionalString(Function<String, Object> read, String key, Consumer<String> warn) {
        Object value = read.apply(key);
        if (value instanceof String) return (String) value;
        if (value != null) warn.accept("Ignoring non-string " + key);
        return "";
    }
}
