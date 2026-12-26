# Homebrew Formula for SedX
# Install with: brew install InkyQuill/sedx/sedx
# Or: brew install --formula ./contrib/homebrew/sedx.rb

class Sedx < Formula
  desc "Safe, modern replacement for GNU sed with automatic backups and rollback"
  homepage "https://github.com/InkyQuill/sedx"
  url "https://github.com/InkyQuill/sedx/archive/refs/tags/v1.2.0.tar.gz"
  sha256 "abf53630c9d0a96e6b3da536b991b419f3f277a1b44b1ba17838497e4c0418e7"
  license "MIT"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
    man1.install "man/sedx.1"
    bash_completion.install "completions/sedx.bash" => "sedx"
    zsh_completion.install "completions/sedx.zsh" => "_sedx"
    fish_completion.install "completions/sedx.fish"
  end

  test do
    (testpath/"test.txt").write("hello world\n")
    ENV["SEDX_HOME"] = testpath.to_s
    system bin/"sedx", "-B", "s/hello/HELLO/", testpath/"test.txt"
    assert_equal "HELLO world\n", (testpath/"test.txt").read
  end
end
