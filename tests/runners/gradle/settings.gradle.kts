pluginManagement {
    plugins {
        // run.sh sets the latest release.
        id("org.gradle.test-retry") version (providers.gradleProperty("testRetryVersion").orNull ?: "1.6.4")
    }
}

rootProject.name = "retry"
