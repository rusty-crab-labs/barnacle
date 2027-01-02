package retry;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.fail;

import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;

class RetryIT {
    @Test
    void passes() {}

    // A rerun can start a new JVM, so the first attempt leaves a file behind.
    @Test
    void failsOnceThenPasses() throws Exception {
        Path marker = Path.of(System.getenv("RETRY_MARKER") + ".RetryIT");
        if (Files.notExists(marker)) {
            Files.createFile(marker);
            fail("first attempt fails");
        }
    }

    @Test
    void alwaysFails() {
        assertEquals(1, 2);
    }
}
