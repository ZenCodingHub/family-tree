
#!/usr/bin/env python3

import re
import subprocess
import sys


def git(*args):
    return subprocess.check_output(
        ["git", *args],
        text=True,
        stderr=subprocess.STDOUT,
    ).strip()


def abort(message):
    print(f"\nError: {message}")
    sys.exit(1)


def get_changelog(previous_tag):
    """Generate a changelog from commits since the previous release."""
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
    # Verify repository and branch
    try:
        branch = git("branch", "--show-current")
    except subprocess.CalledProcessError:
        abort("Not inside a Git repository.")

    if branch != "main":
        abort(f"You must be on main (currently on {branch}).")

    # Ensure working tree is clean
    if git("status", "--porcelain"):
        abort("Working tree is not clean. Commit or stash your changes first.")

    # Fetch latest main and tags
    print("Fetching latest main and tags...")

    try:
        git("fetch", "origin", "main", "--tags")
    except subprocess.CalledProcessError as e:
        abort(e.output)

    # Ensure local main matches remote
    local = git("rev-parse", "HEAD")
    remote = git("rev-parse", "origin/main")

    if local != remote:
        abort("Local main does not match origin/main. Pull or push your changes first.")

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

    print(f"\nCurrent version: v{major}.{minor}.{patch}")
    print("\nSelect release type:")
    print("  1. Major  (breaking changes)")
    print("  2. Minor  (new features)")
    print("  3. Patch  (bug fixes)")

    choice = input("\nRelease type [1/2/3]: ").strip().lower()

    if choice in ("1", "major"):
        major += 1
        minor = 0
        patch = 0
    elif choice in ("2", "minor"):
        minor += 1
        patch = 0
    elif choice in ("3", "patch", "version"):
        patch += 1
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
                if re.fullmatch(r"v\d+\.\d+\.\d+", tag)
                and tuple(map(int, re.fullmatch(
                    r"v(\d+)\.(\d+)\.(\d+)", tag
                ).groups())) == current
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

    print(f"\nProposed release: {new_tag}")
    print(f"Commit: {git('rev-parse', '--short', 'HEAD')}")

    print(f"\nRelease message:\n{default_message}")

    message = input("\nPress Enter to use this message, or enter a custom message: ").strip()

    if not message:
        message = default_message

    print(f"\nFinal release message:\n\n{message}")

    # Confirm release
    confirm = input("\nCreate and push this tag? [y/N]: ").strip().lower()

    if confirm not in ("y", "yes"):
        print("Release cancelled.")
        return

    # Create and push annotated tag
    try:
        git("tag", "-a", new_tag, "-m", message)
        git("push", "origin", new_tag)
    except subprocess.CalledProcessError as e:
        abort(e.output)

    print(f"\nSuccessfully pushed {new_tag}!")
    print("GitHub Actions should now trigger your Docker release workflow.")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        print("\nRelease cancelled by user.")
        sys.exit(1)
