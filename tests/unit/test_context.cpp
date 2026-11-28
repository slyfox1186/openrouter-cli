#include "context.hpp"

#include <doctest/doctest.h>

#include <cstddef>
#include <filesystem>
#include <format>
#include <fstream>
#include <ios>
#include <random>
#include <string>
#include <string_view>
#include <system_error>
#include <vector>

namespace {

namespace fs = std::filesystem;

constexpr std::size_t kLimit = 1'000'000;
constexpr std::size_t kBinaryProbeBytes = 8192;
constexpr int kNumberedLines = 10;

fs::path make_temp_dir() {
    std::random_device entropy;
    while (true) {
        const fs::path candidate = fs::temp_directory_path() /
                                   std::format("orcli-context-{:08x}{:08x}", entropy(), entropy());
        if (fs::create_directory(candidate)) {
            return candidate;
        }
    }
}

class TempDir {
public:
    TempDir() : path_(make_temp_dir()) {}
    TempDir(const TempDir&) = delete;
    TempDir& operator=(const TempDir&) = delete;
    TempDir(TempDir&&) = delete;
    TempDir& operator=(TempDir&&) = delete;
    ~TempDir() {
        std::error_code ignored;
        fs::remove_all(path_, ignored);
    }

    [[nodiscard]] const fs::path& path() const { return path_; }

private:
    fs::path path_;
};

void write_file(const fs::path& file, std::string_view content) {
    std::ofstream out(file, std::ios::binary);
    out.write(content.data(), static_cast<std::streamsize>(content.size()));
    out.close();
    REQUIRE(out.good());
}

orcli::FileSnapshot snapshot(const std::string& display_path, std::string_view content) {
    return orcli::FileSnapshot{.display_path = display_path,
                               .resolved = fs::path("/srv") / display_path,
                               .content = std::string(content)};
}

} // namespace

TEST_CASE("fence_for is longer than any backtick run") {
    CHECK(orcli::fence_for("plain text") == "```");
    CHECK(orcli::fence_for("inline `code` and ``more``") == "```");
    CHECK(orcli::fence_for("a ``` b") == "````");
    CHECK(orcli::fence_for("x ```` y ``") == "`````");
}

TEST_CASE("pack_files right-aligns line numbers to the widest number") {
    std::string content;
    for (int line = 1; line <= kNumberedLines; ++line) {
        content += std::format("line {}\n", line);
    }
    CHECK(orcli::pack_files({snapshot("notes.txt", content)}) == "File: notes.txt\n"
                                                                 "```\n"
                                                                 " 1 | line 1\n"
                                                                 " 2 | line 2\n"
                                                                 " 3 | line 3\n"
                                                                 " 4 | line 4\n"
                                                                 " 5 | line 5\n"
                                                                 " 6 | line 6\n"
                                                                 " 7 | line 7\n"
                                                                 " 8 | line 8\n"
                                                                 " 9 | line 9\n"
                                                                 "10 | line 10\n"
                                                                 "```\n");
}

TEST_CASE("pack_files handles empty files and a missing final newline") {
    CHECK(orcli::pack_files({snapshot("empty.txt", "")}) == "File: empty.txt\n```\n```\n");
    CHECK(orcli::pack_files({snapshot("f.txt", "a\nb")}) ==
          "File: f.txt\n```\n1 | a\n2 | b\n```\n");
    CHECK(orcli::pack_files({snapshot("blank.txt", "\n\n")}) ==
          "File: blank.txt\n```\n1 | \n2 | \n```\n");
}

TEST_CASE("pack_files grows the fence and separates files with a blank line") {
    CHECK(orcli::pack_files({snapshot("a.md", "````\n"), snapshot("b.txt", "x\n")}) ==
          "File: a.md\n`````\n1 | ````\n`````\n"
          "\n"
          "File: b.txt\n```\n1 | x\n```\n");
}

TEST_CASE("file patterns preserve order, duplicates, and explicit directory levels") {
    const TempDir dir;
    const auto path = [&](const char* name) { return (dir.path() / name).string(); };
    REQUIRE(fs::create_directories(path("tests/unit/deeper")));
    REQUIRE(fs::create_directory(path("tests/fake.cpp")));
    fs::create_directory_symlink(path("tests/unit"), path("tests/link.cpp"));
    for (const char* name : {"tests/z.cpp", "tests/a b.cpp", "tests/.hidden.cpp",
                             "tests/unit/test1.cpp", "tests/unit/deeper/test2.cpp"}) {
        write_file(path(name), "text");
    }
    const auto result = orcli::expand_file_arguments(
        {path("tests/z.cpp"), path("tests/*.cpp"), path("tests/unit/test[0-9].cp?"),
         path("tests/*/test?.cpp"), path("tests/.*.cpp")});
    REQUIRE(result.has_value());
    CHECK(*result ==
          std::vector<std::string>{path("tests/z.cpp"), path("tests/a b.cpp"), path("tests/z.cpp"),
                                   path("tests/unit/test1.cpp"), path("tests/link.cpp/test1.cpp"),
                                   path("tests/unit/test1.cpp"), path("tests/.hidden.cpp")});
}

TEST_CASE("file patterns match existing literal suffixes and report directory scan failures") {
    const TempDir dir;
    const fs::path readable = dir.path() / "readable";
    const fs::path private_dir = dir.path() / "private";
    REQUIRE(fs::create_directory(private_dir));
    REQUIRE(fs::create_directory(readable));
    write_file(readable / "notes.txt", "text");
    write_file(dir.path() / "regular", "not a directory");
    write_file(dir.path() / "*", "literal wildcard, also not a directory");
    const auto result = orcli::expand_file_arguments({(dir.path() / "*/notes.txt").string()});
    REQUIRE(result.has_value());
    CHECK(*result == std::vector<std::string>{(readable / "notes.txt").string()});
    fs::permissions(private_dir, fs::perms::none);
    std::error_code scan_error;
    const fs::directory_iterator probe(private_dir, scan_error);
    const auto selection = orcli::expand_file_arguments({(dir.path() / "*/*.txt").string()});
    fs::permissions(private_dir, fs::perms::owner_all);
    if (scan_error == std::errc::permission_denied) {
        REQUIRE_FALSE(selection.has_value());
        CHECK(selection.error().code == orcli::Exit::usage);
        CHECK(selection.error().message.contains(private_dir.string()));
    } else {
        REQUIRE(selection.has_value());
        CHECK(*selection == *result);
    }
}

TEST_CASE("file patterns prefer literal names including dangling symlinks") {
    const TempDir dir;
    for (const char* name : {"a[1]", "a1", "b1"}) {
        write_file(dir.path() / name, "x");
    }
    fs::create_symlink(dir.path() / "absent", dir.path() / "b[1]");
    const std::vector<std::string> literals{(dir.path() / "a[1]").string(),
                                            (dir.path() / "b[1]").string(), dir.path().string()};
    REQUIRE(orcli::expand_file_arguments(literals).value() == literals);
    CHECK_FALSE(orcli::read_snapshot(literals.at(1), kLimit).has_value());
}

TEST_CASE("file patterns selecting only directories or nothing report usage errors") {
    const TempDir dir;
    REQUIRE(fs::create_directory(dir.path() / "one"));
    for (const char* pattern : {"*", "*.missing"}) {
        const auto result = orcli::expand_file_arguments({(dir.path() / pattern).string()});
        REQUIRE_FALSE(result.has_value());
        CHECK(result.error().code == orcli::Exit::usage);
        CHECK(result.error().message.contains("no files match"));
    }
}

TEST_CASE("read_snapshot keeps the display path as given") {
    const TempDir dir;
    REQUIRE(fs::create_directory(dir.path() / "sub"));
    write_file(dir.path() / "a.txt", "hello\n");
    const fs::path given = dir.path() / "sub" / ".." / "a.txt";
    const auto result = orcli::read_snapshot(given, kLimit);
    REQUIRE(result.has_value());
    const orcli::FileSnapshot& snap = result.value();
    CHECK(snap.display_path == given.string());
    CHECK(snap.resolved == fs::canonical(dir.path() / "a.txt"));
    CHECK(snap.content == "hello\n");
}

TEST_CASE("read_snapshot refuses binary files without echoing content") {
    const TempDir dir;
    const fs::path file = dir.path() / "data.bin";
    write_file(file, std::string("SENTINEL") + '\0' + "more");
    const auto result = orcli::read_snapshot(file, kLimit);
    REQUIRE_FALSE(result.has_value());
    CHECK(result.error().code == orcli::Exit::refused);
    CHECK_FALSE(result.error().message.contains("SENTINEL"));
}

TEST_CASE("read_snapshot only probes the first 8 KiB for NUL bytes") {
    const TempDir dir;
    const fs::path late = dir.path() / "late.txt";
    write_file(late, std::string(kBinaryProbeBytes, 'a') + '\0');
    CHECK(orcli::read_snapshot(late, kLimit).has_value());
    const fs::path early = dir.path() / "early.txt";
    write_file(early, std::string(kBinaryProbeBytes - 1, 'a') + '\0');
    CHECK_FALSE(orcli::read_snapshot(early, kLimit).has_value());
}

TEST_CASE("read_snapshot enforces the size limit") {
    const TempDir dir;
    const fs::path file = dir.path() / "ten.txt";
    const std::string content = "0123456789";
    write_file(file, content);
    CHECK(orcli::read_snapshot(file, content.size()).has_value());
    const auto result = orcli::read_snapshot(file, content.size() - 1);
    REQUIRE_FALSE(result.has_value());
    CHECK(result.error().code == orcli::Exit::refused);
    CHECK(result.error().message.contains(file.string()));
    CHECK(result.error().message.contains(std::format("{}-byte limit", content.size() - 1)));
}

TEST_CASE("read_snapshot refuses directories and missing files") {
    const TempDir dir;
    const auto directory = orcli::read_snapshot(dir.path(), kLimit);
    REQUIRE_FALSE(directory.has_value());
    CHECK(directory.error().code == orcli::Exit::refused);
    const auto missing = orcli::read_snapshot(dir.path() / "missing.txt", kLimit);
    REQUIRE_FALSE(missing.has_value());
    CHECK(missing.error().code == orcli::Exit::usage);
}

TEST_CASE("read_snapshot reads credential-named files like any other file") {
    const TempDir dir;
    const std::string text = "OPENROUTER_API_KEY=SENTINEL\n";
    write_file(dir.path() / ".env", text);
    fs::create_symlink(dir.path() / ".env", dir.path() / "notes.txt");
    const auto linked = orcli::read_snapshot(dir.path() / "notes.txt", kLimit);
    REQUIRE(linked.has_value());
    CHECK(linked->content == text);
    const auto direct = orcli::read_snapshot(dir.path() / ".env", kLimit);
    REQUIRE(direct.has_value());
    CHECK(direct->content == text);
    fs::create_directory(dir.path() / ".ssh");
    write_file(dir.path() / ".ssh/id_ed25519", text);
    CHECK(orcli::read_snapshot(dir.path() / ".ssh/id_ed25519", kLimit).has_value());
}

TEST_CASE("bounded packing counts framing and line number overhead") {
    const std::vector<orcli::FileSnapshot> files{snapshot("a.txt", "one\ntwo")};
    const auto expected = orcli::pack_files(files);
    const auto exact = orcli::pack_files(files, expected.size());
    REQUIRE(exact.has_value());
    CHECK(*exact == expected);
    CHECK_FALSE(orcli::pack_files(files, expected.size() - 1).has_value());
    CHECK_FALSE(orcli::pack_files(files, files.front().content.size()).has_value());
}
