plugins {
    java
    id("org.gradle.test-retry")
}

repositories {
    mavenCentral()
}

dependencies {
    testImplementation(platform("org.junit:junit-bom:5.13.4"))
    testImplementation("org.junit.jupiter:junit-jupiter")
    testRuntimeOnly("org.junit.platform:junit-platform-launcher")
}

tasks.test {
    useJUnitPlatform()
    ignoreFailures = true
    retry {
        maxRetries = 1
    }
    reports.junitXml.mergeReruns = providers.gradleProperty("mergeReruns").map(String::toBoolean).orElse(false)
}
