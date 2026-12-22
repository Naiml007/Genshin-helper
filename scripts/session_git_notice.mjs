// Session-start notice: says when the main checkout is not on the default branch, or when finished
// commits are not on it or not on GitHub yet. Prints nothing when all is in order. Reads local git
// state only (no fetch), never changes anything, and stays silent on any error.
// Wired as a SessionStart hook in .claude/settings.json (local). By hand: node scripts/session_git_notice.mjs
import { execFileSync } from 'node:child_process';

const cwd = process.env.CLAUDE_PROJECT_DIR || process.cwd();
const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8', timeout: 4000, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true }).trim();
const count = (range) => Number(git('rev-list', '--count', '--no-merges', range));

try {
  // A linked worktree is meant to sit on its own branch.
  const [dir, common] = git('rev-parse', '--path-format=absolute', '--git-dir', '--git-common-dir').split(/\r?\n/);
  if (dir === common) {
    const branch = git('branch', '--show-current') || '(detached HEAD)';
    const lines = [];
    if (branch !== 'main') lines.push(`- Thư mục chính đang ở nhánh \`${branch}\`, không phải \`main\`.`);
    const open = git('for-each-ref', '--format=%(refname:short)', '--no-merged=main', 'refs/heads').split(/\r?\n/).filter(Boolean);
    for (const b of open) lines.push(`- Nhánh \`${b}\` còn ${count(`main..${b}`)} commit chưa gộp vào \`main\`.`);
    const unpushed = count('origin/main..main');
    if (unpushed > 0) lines.push(`- \`main\` trên máy có ${unpushed} commit chưa đẩy lên GitHub.`);
    if (lines.length > 0) {
      console.log([
        '# Trạng thái git cần báo người dùng',
        ...lines,
        'Báo điều này bằng một câu ngay đầu câu trả lời đầu tiên. Không tự đẩy hay gộp khi chưa được đồng ý.',
        'Việc mới không thuộc nhánh đang mở: tách từ `main` bằng worktree riêng, không làm tiếp trên nhánh đó.'
      ].join('\n'));
    }
  }
} catch {}
