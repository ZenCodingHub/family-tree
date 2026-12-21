
#!/usr/bin/env python3

import re
import subprocess
import sys


# ANSI terminal colours
class C:
    RESET = "\033[0m"

    BOLD = "\033[1m"
    DIM = "\033[2m"

    RED = "\033[31m"
    GREEN = "\033[32m"
    YELLOW = "\033[33m"
    BLUE = "\033[34m"
    MAGENTA = "\033[35m"
    CYAN = "\033[36m"
    WHITE = "\033[97m"
    GREY = "\033[90m"


def colour(text, *styles):
    return f"{''.join(styles)}{text}{C.RESET}"


def git(*args):
    return subprocess.check_output(
        ["git", *args],
        text=True,
        stderr=subprocess.STDOUT,
    ).strip()


def abort(message):
    print(f"\n{colour('✖ ERROR', C.RED, C.BOLD)} {message}")
    sys.exit(1)


def info(message):
    print(f"{colour('ℹ', C.CYAN, C.BOLD)} {message}")


def success(message):
    print(f"{colour('✔', C.GREEN, C.BOLD)} {message}")


def warning(message):
    print(f"{colour('⚠', C.YELLOW, C.BOLD)} {message}")


def heading(message):
    print(f"\n{colour(message, C.CYAN, C.BOLD)}")
    print(colour("─" * len(message), C.GREY))


def prompt(message):
    return input(f"{colour('?', C.YELLOW, C.BOLD)} {message}")


def get_changelog(previous_tag):
    """Generate a plain-text changelog from commits since the previous release."""
    revision = f"{previous_tag}..HEAD" if previous_tag else "HEAD"

    commits = git(
        "log",
        revision,
        "--pretty=format:%s",
    ).splitlines()

    if not commits:
        return ""

    return "\n".join(f"  • {commit}" for commit in commits)


def main():
    print()
    print(colour("╔══════════════════════════════════════╗", C.CYAN, C.BOLD))
    print(colour("║           GIT RELEASE MANAGER        ║", C.CYAN, C.BOLD))
    print(colour("╚══════════════════════════════════════╝", C.CYAN, C.BOLD))

    # Verify repository and branch
    try:
        branch = git("branch", "--show-current")
    except subprocess.CalledProcessError:
        abort("Not inside a Git repository.")

    if branch != "main":
        abort(
            f"You must be on {colour('main', C.GREEN, C.BOLD)} "
            f"(currently on {colour(branch, C.YELLOW)})."
        )

    success(f"Running on branch {colour(branch, C.GREEN, C.BOLD)}")

    # Ensure working tree is clean
    if git("status", "--porcelain"):
        abort("Working tree is not clean. Commit or stash your changes first.")

    success("Working tree is clean.")

    # Fetch latest main and tags
    heading("Synchronising repository")
    info("Fetching latest main and tags...")

    try:
        git("fetch", "origin", "main", "--tags")
    except subprocess.CalledProcessError as e:
        abort(e.output)

    success("Successfully fetched latest changes and tags.")

    # Ensure local main matches remote
    local = git("rev-parse", "HEAD")
    remote = git("rev-parse", "origin/main")

    if local != remote:
        abort("Local main does not match origin/main. Pull or push your changes first.")

    success("Local main matches origin/main.")

    # Find latest semantic version
    tags = git(
        "tag",
        "--list",
        "v*",
        "--sort=-version:refname",
    ).splitlines()

    versions = []

    for tag in tags:
        match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", tag)

        if match:
            versions.append(tuple(map(int, match.groups())))

    current = max(versions, default=(0, 0, 0))
    major, minor, patch = current

    # Display current version
    heading("Current release")

    print(
        f"  {colour('Version:', C.GREY)} "
        f"{colour(f'v{major}.{minor}.{patch}', C.MAGENTA, C.BOLD)}"
    )

    # Select release type
    heading("Select release type")

    print(f"  {colour('1.', C.CYAN, C.BOLD)} Major  {colour('(breaking changes)', C.GREY)}")
    print(f"  {colour('2.', C.CYAN, C.BOLD)} Minor  {colour('(new features)', C.GREY)}")
    print(f"  {colour('3.', C.CYAN, C.BOLD)} Patch  {colour('(bug fixes)', C.GREY)}")

    choice = prompt("Release type [1/2/3]: ").strip().lower()

    if choice in ("1", "major"):
        major += 1
        minor = 0
        patch = 0
        release_type = "Major"
    elif choice in ("2", "minor"):
        minor += 1
        patch = 0
        release_type = "Minor"
    elif choice in ("3", "patch", "version"):
        patch += 1
        release_type = "Patch"
    else:
        abort("Invalid release type.")

    new_tag = f"v{major}.{minor}.{patch}"

    # Get previous semantic version tag
    previous_tag = None

    if versions:
        previous_tag = next(
            (
                tag
                for tag in tags
                if (
                    match := re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", tag)
                )
                and tuple(map(int, match.groups())) == current
            ),
            None,
        )

    # Generate release message
    default_message = f"Release {new_tag}"

    changelog = get_changelog(previous_tag)

    if changelog:
        default_message += (
            "\n\n"
            "What's Changed\n"
            "──────────────\n"
            f"{changelog}"
        )

    # Release preview
    heading("Release preview")

    print(f"  {colour('Version:', C.GREY)} {colour(new_tag, C.MAGENTA, C.BOLD)}")
    print(f"  {colour('Type:', C.GREY)}    {colour(release_type, C.CYAN, C.BOLD)}")
    print(f"  {colour('Commit:', C.GREY)}  {colour(git('rev-parse', '--short', 'HEAD'), C.WHITE, C.BOLD)}")

    if previous_tag:
        print(f"  {colour('Previous:', C.GREY)} {colour(previous_tag, C.DIM)}")

    heading("Release message")

    for line in default_message.splitlines():
        if line == "What's Changed":
            print(colour(line, C.CYAN, C.BOLD))
        elif line.startswith("─"):
            print(colour(line, C.GREY))
        elif line.startswith("  •"):
            print(f"  {colour('•', C.GREEN)}{line[3:]}")
        else:
            print(colour(line, C.WHITE))

    # Customise release message
    message = prompt(
        f"\nPress {colour('Enter', C.GREEN, C.BOLD)} to use the default, "
        "or enter a custom message: "
    ).strip()

    if not message:
        message = default_message
        success("Using generated release message.")
    else:
        success("Using custom release message.")

    # Display final message
    heading("Final release message")

    print(colour(message, C.WHITE))

    # Confirm release
    heading("Confirmation")

    confirm = prompt(
        f"Create and push {colour(new_tag, C.MAGENTA, C.BOLD)}? [y/N]: "
    ).strip().lower()

    if confirm not in ("y", "yes"):
        warning("Release cancelled.")
        return

    # Create and push annotated tag
    heading("Publishing release")

    try:
        info(f"Creating annotated tag {new_tag}...")
        git("tag", "-a", new_tag, "-m", message)
        success("Annotated tag created.")

        info(f"Pushing {new_tag} to origin...")
        git("push", "origin", new_tag)
        success("Tag successfully pushed.")

    except subprocess.CalledProcessError as e:
        abort(e.output)

    # Final result
    print()
    print(colour("╔══════════════════════════════════════╗", C.GREEN, C.BOLD))
    print(colour("║          RELEASE PUBLISHED!          ║", C.GREEN, C.BOLD))
    print(colour("╚══════════════════════════════════════╝", C.GREEN, C.BOLD))

    print(f"\n  {colour('Version:', C.GREY)} {colour(new_tag, C.MAGENTA, C.BOLD)}")
    print(f"  {colour('Commit:', C.GREY)}  {git('rev-parse', '--short', 'HEAD')}")

    success("GitHub Actions should now trigger your Docker release workflow.")

    print()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        print(f"\n\n{colour('✖ Release cancelled by user.', C.YELLOW, C.BOLD)}")
        sys.exit(1)
    except EOFError:
        print(f"\n\n{colour('✖ Input interrupted.', C.YELLOW, C.BOLD)}")
        sys.exit(1)
