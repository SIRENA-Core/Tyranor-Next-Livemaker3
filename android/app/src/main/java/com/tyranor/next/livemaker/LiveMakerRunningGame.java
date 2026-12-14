package com.tyranor.next.livemaker;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Locale;

/**
 * How a launch request relates to the game process that may still be running, plus
 * deterministic save-directory key derivation (mirroring Tyranor-Next-Minori).
 */
public final class LiveMakerRunningGame {
    private LiveMakerRunningGame() {}

    public enum Action {
        /** No game process: start one, discarding any task record left by a dead process. */
        START,
        /** The same request again: bring the running game to the front. */
        RESUME,
        /** Directory or settings changed: end the game process, then start. */
        RESTART
    }

    /** The values the game process reads while starting. NUL cannot occur in any of them. */
    public static String fingerprint(String gameDir, String settingsJson) {
        return String.join("\0", gameDir, settingsJson == null ? "" : settingsJson);
    }

    /** {@code running} is the fingerprint of the last start, or null if it is unknown. */
    public static Action decide(boolean processAlive, String running, String requested) {
        if (!processAlive) return Action.START;
        return requested.equals(running) ? Action.RESUME : Action.RESTART;
    }

    /**
     * Derives the 24-char lowercase hex save identity for {@code canonicalPath}:
     * {@code hex(SHA-256("livemaker\0" + canonicalPath)[0..12])}.
     */
    public static String gameKey(String canonicalPath) {
        try {
            byte[] digest = MessageDigest.getInstance("SHA-256")
                    .digest(("livemaker\0" + canonicalPath).getBytes(StandardCharsets.UTF_8));
            StringBuilder key = new StringBuilder(24);
            for (int i = 0; i < 12; i++) {
                key.append(String.format(Locale.ROOT, "%02x", digest[i] & 0xFF));
            }
            return key.toString();
        } catch (NoSuchAlgorithmException unavailable) {
            throw new IllegalStateException(unavailable);
        }
    }
}
