//! The system's user and group databases, read to tell whether a group's write access
//! to a folder reaches anyone but the folder's owner ([`group_is_owners_alone`]).

/// The system's user and group databases, as far as [`group_is_owners_alone`] reads them.
pub(super) trait Accounts {
    fn account(&self, user: u32) -> Option<Account>;
    fn group(&self, group: u32) -> Option<Group>;
    /// Every user whose primary group is `group`, or `None` when the user database
    /// couldn't be read to its end.
    fn users_with_primary_group(&self, group: u32) -> Option<Vec<u32>>;
}

/// Whether `group` is `owner`'s private group, so that its write access reaches no one
/// else: the owner's primary group, named after the owner, with no one else listed in it
/// and no other account that has it as its primary group. Linux distributions that give
/// every user such a group also make the user's files writable by it (umask 002). The
/// shared name is the rule `pam_umask` applies.
///
/// Anything the databases can't answer is a refusal. The walk through the user database
/// must come to its end and find the owner: one that missed the owner (a directory
/// service that doesn't list its users) could have missed someone else too.
pub(super) fn group_is_owners_alone(accounts: &impl Accounts, owner: u32, group: u32) -> bool {
    let (Some(account), Some(named)) = (accounts.account(owner), accounts.group(group)) else {
        return false;
    };
    account.primary_group == group
        && named.name == account.name
        && named.members.iter().all(|member| *member == account.name)
        && accounts
            .users_with_primary_group(group)
            .is_some_and(|users| users.contains(&owner) && users.iter().all(|user| *user == owner))
}

/// A user, as the system's user database has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Account {
    pub(super) name: std::ffi::CString,
    pub(super) primary_group: u32,
}

/// A group, as the system's group database has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Group {
    pub(super) name: std::ffi::CString,
    /// The users listed as members; those who have it as their primary group needn't be.
    pub(super) members: Vec<std::ffi::CString>,
}

/// The databases of the machine this runs on.
pub(super) struct SystemAccounts;

impl Accounts for SystemAccounts {
    fn account(&self, user: u32) -> Option<Account> {
        Account::of(user)
    }

    fn group(&self, group: u32) -> Option<Group> {
        Group::of(group)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn users_with_primary_group(&self, group: u32) -> Option<Vec<u32>> {
        // The walk's position is the process's: one walk of ours at a time. Other code in
        // the process walking at the same moment can still disturb it, which the caller's
        // demand that the owner be found catches only in part.
        static WALK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _walk = WALK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut users = Vec::new();
        // SAFETY: the three calls have no preconditions; a record `getpwent` returns is
        // valid until the next call, and is read before it.
        let complete = unsafe {
            libc::setpwent();
            let complete = loop {
                // The end of the database and a failure both return null; only `errno`
                // tells them apart, so it is cleared first.
                #[cfg(target_os = "linux")]
                (*libc::__errno_location() = 0);
                #[cfg(target_os = "macos")]
                (*libc::__error() = 0);
                let record = libc::getpwent();
                if record.is_null() {
                    // glibc reports a source with no further entries as ENOENT, and may
                    // report a source it couldn't reach the same way: such a walk passes
                    // as complete.
                    let error = std::io::Error::last_os_error().raw_os_error();
                    break matches!(error, Some(0 | libc::ENOENT));
                }
                if (*record).pw_gid == group {
                    users.push((*record).pw_uid);
                }
            };
            libc::endpwent();
            complete
        };
        complete.then_some(users)
    }

    /// Unknown here: the walk's end can't be told from a failure without `errno`.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn users_with_primary_group(&self, _group: u32) -> Option<Vec<u32>> {
        None
    }
}

/// The most a user or group record's text may grow to while it is looked up.
const RECORD_LIMIT: usize = 1 << 20;

impl Account {
    fn of(user: u32) -> Option<Self> {
        let mut text = vec![0; 1024];
        loop {
            let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut found = std::ptr::null_mut();
            // SAFETY: `record` and `text` are writable for the sizes given, and `found`
            // receives either null or `record`'s address.
            let status = unsafe {
                libc::getpwuid_r(
                    user,
                    record.as_mut_ptr(),
                    text.as_mut_ptr(),
                    text.len(),
                    &mut found,
                )
            };
            match status {
                0 if !found.is_null() => {
                    // SAFETY: the call succeeded, so `found` is the filled `record`, whose
                    // name is a NUL-terminated string in `text`.
                    let (name, primary_group) = unsafe {
                        let record = &*found;
                        (
                            std::ffi::CStr::from_ptr(record.pw_name).to_owned(),
                            record.pw_gid,
                        )
                    };
                    return Some(Self {
                        name,
                        primary_group,
                    });
                }
                libc::ERANGE if text.len() < RECORD_LIMIT => text.resize(text.len() * 2, 0),
                _ => return None,
            }
        }
    }
}

impl Group {
    fn of(group: u32) -> Option<Self> {
        let mut text = vec![0; 1024];
        loop {
            let mut record = std::mem::MaybeUninit::<libc::group>::uninit();
            let mut found = std::ptr::null_mut();
            // SAFETY: `record` and `text` are writable for the sizes given, and `found`
            // receives either null or `record`'s address.
            let status = unsafe {
                libc::getgrgid_r(
                    group,
                    record.as_mut_ptr(),
                    text.as_mut_ptr(),
                    text.len(),
                    &mut found,
                )
            };
            match status {
                0 if !found.is_null() => {
                    let mut members = Vec::new();
                    // SAFETY: the call succeeded, so `found` is the filled `record`: its
                    // name is a NUL-terminated string and its members a null-terminated
                    // array of such strings, all in `text`.
                    let name = unsafe {
                        let record = &*found;
                        let mut member = record.gr_mem;
                        while !member.is_null() && !(*member).is_null() {
                            members.push(std::ffi::CStr::from_ptr(*member).to_owned());
                            member = member.add(1);
                        }
                        std::ffi::CStr::from_ptr(record.gr_name).to_owned()
                    };
                    return Some(Self { name, members });
                }
                libc::ERANGE if text.len() < RECORD_LIMIT => text.resize(text.len() * 2, 0),
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A user database: accounts as (user, name, primary group), groups as (group, name,
    /// listed members), and whether a walk through the accounts reaches its end.
    struct Database {
        accounts: Vec<(u32, &'static str, u32)>,
        groups: Vec<(u32, &'static str, Vec<&'static str>)>,
        readable: bool,
    }

    impl Accounts for Database {
        fn account(&self, user: u32) -> Option<Account> {
            let (_, name, primary_group) = self.accounts.iter().find(|(id, ..)| *id == user)?;
            Some(Account {
                name: std::ffi::CString::new(*name).unwrap(),
                primary_group: *primary_group,
            })
        }

        fn group(&self, group: u32) -> Option<Group> {
            let (_, name, members) = self.groups.iter().find(|(id, ..)| *id == group)?;
            Some(Group {
                name: std::ffi::CString::new(*name).unwrap(),
                members: members
                    .iter()
                    .map(|member| std::ffi::CString::new(*member).unwrap())
                    .collect(),
            })
        }

        fn users_with_primary_group(&self, group: u32) -> Option<Vec<u32>> {
            let users = self.accounts.iter();
            self.readable.then(|| {
                users
                    .filter(|(.., primary)| *primary == group)
                    .map(|(user, ..)| *user)
                    .collect()
            })
        }
    }

    /// `me` (1000) with the private group `me` (1000), and `guest` (1001) with its own.
    fn private_groups() -> Database {
        Database {
            accounts: vec![(1000, "me", 1000), (1001, "guest", 1001)],
            groups: vec![(1000, "me", vec![]), (1001, "guest", vec![])],
            readable: true,
        }
    }

    #[test]
    fn a_private_group_is_the_users_primary_group_by_their_name_with_no_one_else_in_it() {
        let database = private_groups();
        assert!(group_is_owners_alone(&database, 1000, 1000));
        assert!(
            !group_is_owners_alone(&database, 1000, 1001),
            "another user's private group"
        );
        assert!(!group_is_owners_alone(&database, 1000, 7), "no such group");
        assert!(!group_is_owners_alone(&database, 7, 1000), "no such user");

        let mut listed = private_groups();
        listed.groups[0].2 = vec!["me"];
        assert!(group_is_owners_alone(&listed, 1000, 1000));
        listed.groups[0].2 = vec!["me", "guest"];
        assert!(
            !group_is_owners_alone(&listed, 1000, 1000),
            "someone was added to it"
        );

        let mut shared_by_name = private_groups();
        shared_by_name.groups[0].1 = "users";
        assert!(!group_is_owners_alone(&shared_by_name, 1000, 1000));
    }

    #[test]
    fn a_group_another_account_has_as_its_primary_group_is_not_private() {
        let mut database = private_groups();
        // Not listed as a member: a primary group's users aren't.
        database.accounts[1].2 = 1000;
        assert!(!group_is_owners_alone(&database, 1000, 1000));
    }

    #[test]
    fn a_user_database_that_cant_be_read_in_full_makes_no_group_private() {
        let mut unreadable = private_groups();
        unreadable.readable = false;
        assert!(!group_is_owners_alone(&unreadable, 1000, 1000));

        // A walk that ends without the owner (a directory that doesn't list its users)
        // can't say who else it left out.
        struct Unlisted(Database);
        impl Accounts for Unlisted {
            fn account(&self, user: u32) -> Option<Account> {
                self.0.account(user)
            }
            fn group(&self, group: u32) -> Option<Group> {
                self.0.group(group)
            }
            fn users_with_primary_group(&self, _group: u32) -> Option<Vec<u32>> {
                Some(Vec::new())
            }
        }
        assert!(!group_is_owners_alone(
            &Unlisted(private_groups()),
            1000,
            1000
        ));
    }

    /// The databases the rule reads answer for this user, whose primary group on macOS
    /// (`staff`) is everyone's.
    #[test]
    fn this_users_account_and_group_are_found() {
        // SAFETY: neither call has preconditions.
        let (me, group) = unsafe { (libc::geteuid(), libc::getegid()) };
        let account = SystemAccounts
            .account(me)
            .expect("this user has an account");
        assert!(!account.name.as_bytes().is_empty());
        assert!(SystemAccounts.group(account.primary_group).is_some());
        assert_eq!(SystemAccounts.account(u32::MAX - 7), None);
        assert_eq!(SystemAccounts.group(u32::MAX - 7), None);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let users = SystemAccounts
                .users_with_primary_group(account.primary_group)
                .expect("the user database is read to its end");
            assert!(users.contains(&me), "{users:?}");
        }
        #[cfg(target_os = "macos")]
        assert!(!group_is_owners_alone(&SystemAccounts, me, group));
        #[cfg(not(target_os = "macos"))]
        let _ = group;
    }
}
